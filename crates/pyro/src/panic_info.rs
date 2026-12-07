//! Panic hook that prints the main executable's load address and build
//! identifier once on panic so stripped npm binaries can be symbolized offline
//! against the matching release archive's unstripped binary (`atos` / `addr2line`).

use std::sync::atomic::{AtomicBool, Ordering};

/// Installs the panic hook wrapping the default hook.
pub(crate) fn install() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        prev(info);
        static PRINTED: AtomicBool = AtomicBool::new(false);
        if !PRINTED.swap(true, Ordering::Relaxed) {
            eprintln!("{}", format_image_info());
        }
    }));
}

fn format_image_info() -> String {
    let ver = env!("CARGO_PKG_VERSION");

    #[cfg(target_os = "macos")]
    {
        let (load, slide, uuid) = macos_image_info();
        let uuid_part = uuid.map_or_else(String::new, |u| format!(" uuid={u}"));
        format!(
            "pyro image: version={ver} load=0x{load:x} slide=0x{slide:x}{uuid_part}\n\
             symbolize: atos -o <unstripped-pyro> -l 0x{load:x} <addrs...>"
        )
    }

    #[cfg(target_os = "linux")]
    {
        let (load, build_id) = linux_image_info();
        let id_part = build_id.map_or_else(String::new, |id| format!(" build-id={id}"));
        format!(
            "pyro image: version={ver} load=0x{load:x}{id_part}\n\
             symbolize: addr2line -e <unstripped-pyro> <addr - 0x{load:x}>"
        )
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        format!("pyro image: version={ver}")
    }
}

#[cfg(target_os = "macos")]
fn macos_image_info() -> (usize, isize, Option<String>) {
    const MH_MAGIC_64: u32 = 0xfeed_facf;
    const LC_UUID: u32 = 0x1b;
    const HEADER_64_SIZE: usize = 32;

    unsafe extern "C" {
        fn _dyld_get_image_header(index: u32) -> *const libc::c_void;
        fn _dyld_get_image_vmaddr_slide(index: u32) -> isize;
    }

    // SAFETY: image 0 is the main executable and always present in the process.
    let header = unsafe { _dyld_get_image_header(0) };
    let slide = unsafe { _dyld_get_image_vmaddr_slide(0) };
    if header.is_null() {
        return (0, slide, None);
    }

    let base = header.cast::<u8>();
    // SAFETY: `header` points to the mapped 64-bit Mach-O header of image 0.
    let magic = unsafe { core::ptr::read_unaligned(base.cast::<u32>()) };
    if magic != MH_MAGIC_64 {
        return (header as usize, slide, None);
    }
    let ncmds = unsafe { core::ptr::read_unaligned(base.add(16).cast::<u32>()) };
    let mut offset = HEADER_64_SIZE;
    let mut uuid = None;
    for _ in 0..ncmds {
        // SAFETY: walking load commands inside the mapped Mach-O header.
        let cmd = unsafe { core::ptr::read_unaligned(base.add(offset).cast::<u32>()) };
        let cmdsize = unsafe { core::ptr::read_unaligned(base.add(offset + 4).cast::<u32>()) } as usize;
        if cmdsize < 8 {
            break;
        }
        if cmd == LC_UUID && cmdsize >= 24 {
            let mut bytes = [0u8; 16];
            // SAFETY: `cmdsize >= 24` guarantees 16 UUID bytes at `offset + 8`.
            unsafe { core::ptr::copy_nonoverlapping(base.add(offset + 8), bytes.as_mut_ptr(), 16) };
            uuid = Some(format!(
                "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
                bytes[0], bytes[1], bytes[2], bytes[3],
                bytes[4], bytes[5],
                bytes[6], bytes[7],
                bytes[8], bytes[9],
                bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
            ));
            break;
        }
        offset += cmdsize;
    }
    (header as usize, slide, uuid)
}

#[cfg(target_os = "linux")]
fn linux_image_info() -> (usize, Option<String>) {
    use core::ffi::{c_int, c_void};

    const NT_GNU_BUILD_ID: u32 = 3;

    #[repr(C)]
    struct State {
        found: bool,
        load: usize,
        build_id: Option<String>,
    }

    unsafe extern "C" fn callback(
        info: *mut libc::dl_phdr_info,
        _size: libc::size_t,
        data: *mut c_void,
    ) -> c_int {
        // SAFETY: `info` and `data` are provided by `dl_iterate_phdr` for our `State`.
        unsafe {
            let state = &mut *data.cast::<State>();
            if state.found || info.is_null() {
                return 1;
            }
            state.found = true;
            state.load = (*info).dlpi_addr as usize;
            let phdrs = core::slice::from_raw_parts((*info).dlpi_phdr, (*info).dlpi_phnum as usize);
            for ph in phdrs {
                if ph.p_type != libc::PT_NOTE || ph.p_memsz == 0 {
                    continue;
                }
                let start = ((*info).dlpi_addr as usize).wrapping_add(ph.p_vaddr as usize) as *const u8;
                let len = ph.p_memsz as usize;
                let mut pos = 0usize;
                while pos + 12 <= len {
                    let namesz = core::ptr::read_unaligned(start.add(pos).cast::<u32>()) as usize;
                    let descsz = core::ptr::read_unaligned(start.add(pos + 4).cast::<u32>()) as usize;
                    let ntype = core::ptr::read_unaligned(start.add(pos + 8).cast::<u32>());
                    let name_off = pos + 12;
                    let name_aligned = (namesz + 3) & !3;
                    let desc_off = name_off + name_aligned;
                    let desc_aligned = (descsz + 3) & !3;
                    if desc_off + desc_aligned > len {
                        break;
                    }
                    if ntype == NT_GNU_BUILD_ID && namesz == 4 {
                        let name = core::slice::from_raw_parts(start.add(name_off), 4);
                        if name == b"GNU\0" {
                            let desc = core::slice::from_raw_parts(start.add(desc_off), descsz);
                            let mut hex = String::with_capacity(descsz * 2);
                            for b in desc {
                                use core::fmt::Write;
                                let _ = write!(hex, "{b:02x}");
                            }
                            state.build_id = Some(hex);
                            break;
                        }
                    }
                    pos = desc_off + desc_aligned;
                }
                if state.build_id.is_some() {
                    break;
                }
            }
            1
        }
    }

    let mut state = State { found: false, load: 0, build_id: None };
    // SAFETY: `callback` only reads the first `dl_phdr_info` and writes to `state`.
    unsafe {
        libc::dl_iterate_phdr(Some(callback), (&raw mut state).cast::<c_void>());
    }
    (state.load, state.build_id)
}

#[cfg(test)]
mod tests {
    use super::format_image_info;

    #[test]
    fn image_info_includes_version_and_platform_load_address() {
        let info = format_image_info();
        assert!(info.contains("pyro image: version="), "{info}");

        #[cfg(target_os = "macos")]
        {
            assert!(info.contains("load=0x"), "{info}");
            let load_hex = info
                .split("load=0x")
                .nth(1)
                .and_then(|s| s.split_whitespace().next())
                .unwrap();
            let load = usize::from_str_radix(load_hex, 16).unwrap();
            assert_ne!(load, 0);
            assert_eq!(load & 0xfff, 0);
            let uuid = info
                .split("uuid=")
                .nth(1)
                .and_then(|s| s.split_whitespace().next())
                .unwrap();
            assert_eq!(uuid.len(), 36, "{uuid}");
        }

        #[cfg(target_os = "linux")]
        {
            assert!(info.contains("load=0x"), "{info}");
        }
    }
}
