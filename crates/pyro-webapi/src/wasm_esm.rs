//! WebAssembly ES module integration (`application/wasm` module scripts).
//!
//! Synthesizes an ES module JavaScript shim for a valid WebAssembly binary so
//! JavaScriptCore links Wasm imports, ES module cycles (TDZ `ReferenceError` ->
//! `WebAssembly.LinkError`), live mutable global bindings, `wasm:js-string`
//! builtins, and `wasm:js/string-constants` through the standard ES module graph.

use std::collections::HashMap;
use std::fmt::Write as _;

const WASM_MAGIC_AND_VERSION: [u8; 8] = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
const VALTYPE_V128: u8 = 0x7B;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GlobalInfo {
    is_v128: bool,
    mutable: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct ImportEntry {
    module: String,
    name: String,
}

#[derive(Debug, PartialEq, Eq)]
struct ExportEntry {
    name: String,
    kind: u8,
    index: u32,
}

#[derive(Debug, Default)]
struct ParsedWasmModule {
    /// Distinct external ES module specifiers in first-appearance order.
    external_modules: Vec<String>,
    /// External imports `(module_idx_into_external_modules, import_name)`.
    external_imports: Vec<(usize, String)>,
    globals: Vec<GlobalInfo>,
    exports: Vec<ExportEntry>,
    use_js_string_builtins: bool,
    use_string_constants: bool,
    has_reserved_name_error: bool,
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_byte(&mut self) -> Result<u8, ()> {
        let b = *self.data.get(self.pos).ok_or(())?;
        self.pos += 1;
        Ok(b)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], ()> {
        let end = self.pos.checked_add(len).ok_or(())?;
        if end > self.data.len() {
            return Err(());
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn skip(&mut self, len: usize) -> Result<(), ()> {
        let end = self.pos.checked_add(len).ok_or(())?;
        if end > self.data.len() {
            return Err(());
        }
        self.pos = end;
        Ok(())
    }

    fn read_u32_leb(&mut self) -> Result<u32, ()> {
        let mut result: u32 = 0;
        for shift in (0..35).step_by(7) {
            let byte = self.read_byte()?;
            let low = u32::from(byte & 0x7F);
            if shift == 28 && (byte & 0xF0) != 0 {
                return Err(());
            }
            result |= low << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
        }
        Err(())
    }

    fn skip_sleb(&mut self, max_bits: u32) -> Result<(), ()> {
        let max_bytes = max_bits.div_ceil(7) as usize;
        for _ in 0..max_bytes {
            let byte = self.read_byte()?;
            if (byte & 0x80) == 0 {
                return Ok(());
            }
        }
        Err(())
    }

    fn read_name(&mut self) -> Result<String, ()> {
        let len = self.read_u32_leb()? as usize;
        let bytes = self.read_bytes(len)?;
        std::str::from_utf8(bytes).map(|s| s.to_owned()).map_err(|_| ())
    }

    fn read_valtype(&mut self) -> Result<u8, ()> {
        let b = self.read_byte()?;
        if b == 0x63 || b == 0x64 {
            // (ref ht) / (ref null ht) carry an s33 heaptype immediate.
            self.skip_sleb(33)?;
        }
        Ok(b)
    }

    fn skip_limits(&mut self) -> Result<(), ()> {
        let flags = self.read_byte()?;
        self.skip_sleb(64)?; // minimum (u32 or u64 LEB128)
        if (flags & 0x01) != 0 {
            self.skip_sleb(64)?; // maximum
        }
        if (flags & 0x08) != 0 {
            self.read_u32_leb()?; // custom page size
        }
        Ok(())
    }

    fn skip_const_expr(&mut self) -> Result<(), ()> {
        loop {
            let op = self.read_byte()?;
            match op {
                0x0B => return Ok(()),
                0x41 => self.skip_sleb(32)?,       // i32.const
                0x42 => self.skip_sleb(64)?,       // i64.const
                0x43 => self.skip(4)?,             // f32.const
                0x44 => self.skip(8)?,             // f64.const
                0x23 => { self.read_u32_leb()?; }  // global.get
                0xD0 => self.skip_sleb(33)?,       // ref.null
                0xD2 => { self.read_u32_leb()?; }  // ref.func
                // Extended-const & nullability zero-immediate instructions.
                0x6A | 0x6B | 0x6C | 0x7C | 0x7D | 0x7E | 0xD1 => {}
                0xFD => {
                    let sub = self.read_u32_leb()?;
                    if sub == 12 {
                        self.skip(16)?; // v128.const
                    } else {
                        return Err(());
                    }
                }
                0xFB => {
                    // Common GC constant expressions.
                    let sub = self.read_u32_leb()?;
                    match sub {
                        0 | 1 | 6 | 7 => { self.read_u32_leb()?; }
                        8 => {
                            self.read_u32_leb()?;
                            self.read_u32_leb()?;
                        }
                        28 => {} // ref.i31
                        _ => return Err(()),
                    }
                }
                _ => return Err(()),
            }
        }
    }
}

fn is_reserved_name(s: &str) -> bool {
    s.starts_with("wasm:") || s.starts_with("wasm-js:")
}

fn parse_wasm_module(bytes: &[u8]) -> Result<ParsedWasmModule, ()> {
    if bytes.len() < 8 || bytes[..8] != WASM_MAGIC_AND_VERSION {
        return Err(());
    }
    let mut r = Reader::new(&bytes[8..]);
    let mut parsed = ParsedWasmModule::default();
    let mut module_indices: HashMap<String, usize> = HashMap::new();

    while r.remaining() > 0 {
        let sec_id = r.read_byte()?;
        let sec_len = r.read_u32_leb()? as usize;
        let sec_bytes = r.read_bytes(sec_len)?;
        let mut sr = Reader::new(sec_bytes);

        match sec_id {
            2 => {
                // Import section
                let count = sr.read_u32_leb()?;
                for _ in 0..count {
                    let module = sr.read_name()?;
                    let name = sr.read_name()?;
                    let kind = sr.read_byte()?;
                    let global_info = match kind {
                        0x00 => {
                            sr.read_u32_leb()?;
                            None
                        }
                        0x01 => {
                            sr.read_valtype()?;
                            sr.skip_limits()?;
                            None
                        }
                        0x02 => {
                            sr.skip_limits()?;
                            None
                        }
                        0x03 => {
                            let valtype = sr.read_valtype()?;
                            let mutable = sr.read_byte()? != 0;
                            Some(GlobalInfo {
                                is_v128: valtype == VALTYPE_V128,
                                mutable,
                            })
                        }
                        0x04 => {
                            sr.read_byte()?;
                            sr.read_u32_leb()?;
                            None
                        }
                        _ => return Err(()),
                    };
                    if let Some(info) = global_info {
                        parsed.globals.push(info);
                    }
                    let entry = ImportEntry { module, name };
                    if entry.module == "wasm:js-string" {
                        if is_reserved_name(&entry.name) {
                            parsed.has_reserved_name_error = true;
                        } else {
                            parsed.use_js_string_builtins = true;
                        }
                    } else if entry.module == "wasm:js/string-constants" {
                        if is_reserved_name(&entry.name) {
                            parsed.has_reserved_name_error = true;
                        } else {
                            parsed.use_string_constants = true;
                        }
                    } else if is_reserved_name(&entry.module) || is_reserved_name(&entry.name) {
                        parsed.has_reserved_name_error = true;
                    } else {
                        let m_idx = *module_indices
                            .entry(entry.module.clone())
                            .or_insert_with(|| {
                                let idx = parsed.external_modules.len();
                                parsed.external_modules.push(entry.module);
                                idx
                            });
                        parsed.external_imports.push((m_idx, entry.name));
                    }
                }
            }
            6 => {
                // Global section
                let count = sr.read_u32_leb()?;
                for _ in 0..count {
                    let valtype = sr.read_valtype()?;
                    let mutable = sr.read_byte()? != 0;
                    sr.skip_const_expr()?;
                    parsed.globals.push(GlobalInfo {
                        is_v128: valtype == VALTYPE_V128,
                        mutable,
                    });
                }
            }
            7 => {
                // Export section
                let count = sr.read_u32_leb()?;
                for _ in 0..count {
                    let name = sr.read_name()?;
                    let kind = sr.read_byte()?;
                    let index = sr.read_u32_leb()?;
                    if is_reserved_name(&name) {
                        parsed.has_reserved_name_error = true;
                    }
                    parsed.exports.push(ExportEntry { name, kind, index });
                }
            }
            _ => {}
        }
    }

    Ok(parsed)
}

fn push_js_string_literal(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\x7F' || (c as u32) >= 0x80 => {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) & 63] as char);
        out.push(TABLE[(n >> 12) & 63] as char);
        out.push(if chunk.len() > 1 { TABLE[(n >> 6) & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[n & 63] as char } else { '=' });
    }
    out
}

/// Transpile raw WebAssembly module bytes into an ES module JS script.
pub(crate) fn transpile(bytes: &[u8]) -> String {
    let b64 = encode_base64(bytes);
    let Ok(parsed) = parse_wasm_module(bytes) else {
        // Malformed bytecode: compile at module evaluation time so callers
        // receive a real WebAssembly.CompileError.
        return format!(
            "const __esm = WebAssembly[Symbol.for(\"pyro.wasmEsm\")];\n\
             __esm.compile(__esm.b64(\"{b64}\"));\n"
        );
    };

    let mut out = String::with_capacity(b64.len() + 512);
    for (idx, specifier) in parsed.external_modules.iter().enumerate() {
        let _ = write!(out, "import * as __m{idx} from ");
        push_js_string_literal(&mut out, specifier);
        out.push_str(";\n");
    }

    if !parsed.exports.is_empty() {
        out.push_str("let ");
        for idx in 0..parsed.exports.len() {
            if idx > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "__e{idx}");
        }
        out.push_str(";\nexport { ");
        for (idx, exp) in parsed.exports.iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "__e{idx} as ");
            push_js_string_literal(&mut out, &exp.name);
        }
        out.push_str(" };\n");
    }

    out.push_str("const __esm = WebAssembly[Symbol.for(\"pyro.wasmEsm\")];\n");
    let compile_opts = match (parsed.use_js_string_builtins, parsed.use_string_constants) {
        (true, true) => {
            ", { builtins: [\"js-string\"], importedStringConstants: \"wasm:js/string-constants\" }"
        }
        (true, false) => ", { builtins: [\"js-string\"] }",
        (false, true) => ", { importedStringConstants: \"wasm:js/string-constants\" }",
        (false, false) => "",
    };
    let _ = writeln!(
        out,
        "const __mod = __esm.compile(__esm.b64(\"{b64}\"){compile_opts});"
    );

    if parsed.has_reserved_name_error {
        out.push_str("throw new __esm.LinkError(\"Reserved wasm: or wasm-js: name\");\n");
        return out;
    }

    out.push_str("const __imp = { __proto__: null };\n");
    for (idx, specifier) in parsed.external_modules.iter().enumerate() {
        let _ = write!(out, "const __r{idx} = __esm.getUrl(import.meta.resolve(");
        push_js_string_literal(&mut out, specifier);
        let _ = writeln!(out, ")) || __m{idx};");
        let _ = write!(out, "const __i{idx} = {{ __proto__: null }};\n__esm.def(__imp, ");
        push_js_string_literal(&mut out, specifier);
        let _ = writeln!(out, ", __i{idx});");
    }

    for &(m_idx, ref name) in &parsed.external_imports {
        let _ = write!(out, "__esm.def(__i{m_idx}, ");
        push_js_string_literal(&mut out, name);
        let _ = write!(out, ", __esm.read(__r{m_idx}, ");
        push_js_string_literal(&mut out, name);
        out.push_str("));\n");
    }

    out.push_str("const __inst = __esm.inst(__mod, __imp);\n");
    out.push_str("__esm.regUrl(import.meta.url, __inst.exports);\n");

    for (idx, exp) in parsed.exports.iter().enumerate() {
        let global_info = (exp.kind == 0x03)
            .then(|| parsed.globals.get(exp.index as usize).copied())
            .flatten();

        if matches!(global_info, Some(g) if g.is_v128) {
            continue;
        }

        let exp_access = {
            let mut s = String::from("__inst.exports[");
            push_js_string_literal(&mut s, &exp.name);
            s.push(']');
            s
        };

        match exp.kind {
            0x00 => {
                let _ = writeln!(out, "__e{idx} = __esm.wrapFn({exp_access}, __inst);");
            }
            0x03 => {
                let _ = writeln!(out, "const __g{idx} = {exp_access};");
                let _ = writeln!(out, "__e{idx} = __g{idx}.value;");
                if global_info.is_some_and(|g| g.mutable) {
                    let _ = writeln!(out, "__esm.addSync(() => {{ __e{idx} = __g{idx}.value; }});");
                }
            }
            _ => {
                let _ = writeln!(out, "__e{idx} = __esm.regObj({exp_access}, __inst);");
            }
        }
    }

    out.push_str("__esm.syncAll();\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_str_sec(out: &mut Vec<u8>, s: &str) {
        out.push(s.len() as u8);
        out.extend_from_slice(s.as_bytes());
    }

    fn wrap_section(id: u8, payload: &[u8]) -> Vec<u8> {
        let mut sec = vec![id, payload.len() as u8];
        sec.extend_from_slice(payload);
        sec
    }

    #[test]
    fn parses_imports_globals_and_exports() {
        let mut wasm = WASM_MAGIC_AND_VERSION.to_vec();
        // Type section: 1 func () -> ()
        wasm.extend(wrap_section(1, &[1, 0x60, 0, 0]));
        // Import section: "./dep.js"."g" (mut i32 global), "wasm:js-string"."length" (func)
        let mut imp = vec![2];
        push_str_sec(&mut imp, "./dep.js");
        push_str_sec(&mut imp, "g");
        imp.extend_from_slice(&[0x03, 0x7F, 0x01]);
        push_str_sec(&mut imp, "wasm:js-string");
        push_str_sec(&mut imp, "length");
        imp.extend_from_slice(&[0x00, 0x00]);
        wasm.extend(wrap_section(2, &imp));
        // Global section: v128 immutable global
        let glob = vec![
            1,
            0x7B,
            0x00,
            0xFD,
            0x0C,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0x0B,
        ];
        wasm.extend(wrap_section(6, &glob));
        // Export section: mut_g (global 0), vec (global 1), emoji name
        let mut exp = vec![3];
        push_str_sec(&mut exp, "mut_g");
        exp.extend_from_slice(&[0x03, 0x00]);
        push_str_sec(&mut exp, "vec");
        exp.extend_from_slice(&[0x03, 0x01]);
        push_str_sec(&mut exp, "🚀\"hi");
        exp.extend_from_slice(&[0x00, 0x00]);
        wasm.extend(wrap_section(7, &exp));

        let parsed = parse_wasm_module(&wasm).unwrap();
        assert!(!parsed.has_reserved_name_error);
        assert!(parsed.use_js_string_builtins);
        assert!(!parsed.use_string_constants);
        assert_eq!(parsed.external_modules, vec!["./dep.js"]);
        assert_eq!(parsed.external_imports, vec![(0, "g".to_owned())]);
        assert_eq!(
            parsed.globals,
            vec![
                GlobalInfo { is_v128: false, mutable: true },
                GlobalInfo { is_v128: true, mutable: false },
            ]
        );

        let js = transpile(&wasm);
        assert!(js.contains("import * as __m0 from \"./dep.js\";"));
        assert!(js.contains("{ builtins: [\"js-string\"] }"));
        assert!(js.contains("__e0 as \"mut_g\""));
        assert!(js.contains("__e2 as \"\\u{1f680}\\\"hi\""));
        assert!(js.contains("addSync"));
        // v128 global export must not call .value during module evaluation
        assert!(!js.contains("__inst.exports[\"vec\"].value"));
    }

    #[test]
    fn flags_reserved_import_and_export_names() {
        let mut wasm = WASM_MAGIC_AND_VERSION.to_vec();
        let mut imp = vec![1];
        push_str_sec(&mut imp, "wasm:unknown");
        push_str_sec(&mut imp, "x");
        imp.extend_from_slice(&[0x03, 0x7F, 0x00]);
        wasm.extend(wrap_section(2, &imp));

        let parsed = parse_wasm_module(&wasm).unwrap();
        assert!(parsed.has_reserved_name_error);
        let js = transpile(&wasm);
        assert!(js.contains("throw new __esm.LinkError"));
        assert!(!js.contains("import * as"));

        let mut wasm_exp = WASM_MAGIC_AND_VERSION.to_vec();
        let mut exp = vec![1];
        push_str_sec(&mut exp, "wasm-js:foo");
        exp.extend_from_slice(&[0x03, 0x00]);
        wasm_exp.extend(wrap_section(7, &exp));
        assert!(parse_wasm_module(&wasm_exp).unwrap().has_reserved_name_error);
    }

    #[test]
    fn malformed_wasm_falls_back_to_compile_error() {
        let js = transpile(b"\0asm\x02\0\0\0");
        assert!(js.contains("__esm.compile("));
        assert!(!js.contains("export {"));
    }
}
