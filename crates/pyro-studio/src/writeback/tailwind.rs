//! CSS to Tailwind v4: which utility says `padding: 24px`, which group of utilities a class belongs
//! to (so `p-6` replaces `p-4`), and the project's theme tokens a colour or radius can be named by.

use std::path::Path;

/// A colour as 8-bit channels and alpha 0..=1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: f64,
}

impl Rgba {
    /// `#rrggbb`, or `#rrggbbaa` with alpha.
    pub fn hex(&self) -> String {
        if (self.a - 1.0).abs() < 0.002 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, (self.a * 255.0).round() as u8)
        }
    }
}

/// Hex (3, 4, 6, 8 digits), `rgb()`/`rgba()` in either syntax, `transparent`, `white`, `black`.
pub fn parse_color(v: &str) -> Option<Rgba> {
    let v = v.trim().to_ascii_lowercase();
    match v.as_str() {
        "white" => return Some(Rgba { r: 255, g: 255, b: 255, a: 1.0 }),
        "black" => return Some(Rgba { r: 0, g: 0, b: 0, a: 1.0 }),
        "transparent" => return Some(Rgba { r: 0, g: 0, b: 0, a: 0.0 }),
        _ => {}
    }
    if let Some(h) = v.strip_prefix('#') {
        let d: Option<Vec<u8>> = h.chars().map(|c| c.to_digit(16).map(|x| x as u8)).collect();
        let d = d?;
        return match d.len() {
            3 | 4 => Some(Rgba { r: d[0] * 17, g: d[1] * 17, b: d[2] * 17, a: d.get(3).map_or(1.0, |x| f64::from(x * 17) / 255.0) }),
            6 | 8 => Some(Rgba { r: d[0] * 16 + d[1], g: d[2] * 16 + d[3], b: d[4] * 16 + d[5], a: if d.len() == 8 { f64::from(d[6] * 16 + d[7]) / 255.0 } else { 1.0 } }),
            _ => None,
        };
    }
    let inner = v.strip_prefix("rgba(").or_else(|| v.strip_prefix("rgb("))?.strip_suffix(')')?;
    let parts: Vec<&str> = inner.split(|c: char| c == ',' || c == '/' || c.is_whitespace()).filter(|s| !s.is_empty()).collect();
    if parts.len() < 3 {
        return None;
    }
    let ch = |s: &str| -> Option<u8> {
        if let Some(p) = s.strip_suffix('%') {
            p.parse::<f64>().ok().map(|x| (x * 2.55).round().clamp(0.0, 255.0) as u8)
        } else {
            s.parse::<f64>().ok().map(|x| x.round().clamp(0.0, 255.0) as u8)
        }
    };
    let a = match parts.get(3) {
        Some(s) => s.strip_suffix('%').map_or_else(|| s.parse::<f64>().ok(), |p| p.parse::<f64>().ok().map(|x| x / 100.0))?,
        None => 1.0,
    };
    Some(Rgba { r: ch(parts[0])?, g: ch(parts[1])?, b: ch(parts[2])?, a })
}

/// The project's tokens a utility can name.
#[derive(Clone, Debug, Default)]
pub struct Theme {
    /// `--color-brand` as `(brand, colour)`.
    pub colors: Vec<(String, Rgba)>,
    /// `--radius-card` as `(card, px)`.
    pub radii: Vec<(String, f64)>,
}

impl Theme {
    pub fn load(root: &Path) -> Theme {
        let mut t = Theme::default();
        for (name, value) in super::theme_css::project_tokens(root) {
            if let Some(n) = name.strip_prefix("--color-") {
                if let Some(c) = parse_color(&value) {
                    t.colors.push((n.to_string(), c));
                }
            } else if let Some(n) = name.strip_prefix("--radius-") {
                if let Some(px) = px_of(&value) {
                    t.radii.push((n.to_string(), px));
                }
            }
        }
        t
    }

    fn color_name(&self, c: Rgba) -> Option<&str> {
        self.colors.iter().find(|(_, x)| x.r == c.r && x.g == c.g && x.b == c.b && (x.a - c.a).abs() < 0.01).map(|(n, _)| n.as_str())
    }
}

/// A length in px: `12px`, `1.5rem`, `0`.
pub fn px_of(v: &str) -> Option<f64> {
    let v = v.trim();
    if v == "0" {
        return Some(0.0);
    }
    if let Some(n) = v.strip_suffix("px") {
        return n.trim().parse().ok();
    }
    if let Some(n) = v.strip_suffix("rem").or_else(|| v.strip_suffix("em")) {
        return n.trim().parse::<f64>().ok().map(|x| x * 16.0);
    }
    None
}

fn num(x: f64) -> String {
    if (x - x.round()).abs() < 1e-6 {
        format!("{}", x.round() as i64)
    } else {
        let s = format!("{x:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// `px` on the spacing scale: `6` for 24px, `1.5` for 6px, `px` for 1px; None when off the scale.
fn spacing_step(px: f64) -> Option<String> {
    if px.abs() < 1e-6 {
        return Some("0".into());
    }
    if (px - 1.0).abs() < 1e-6 {
        return Some("px".into());
    }
    let n = px / 4.0;
    if (n * 2.0 - (n * 2.0).round()).abs() < 1e-6 && n > 0.0 {
        return Some(num(n));
    }
    None
}

/// An arbitrary value: spaces become `_`.
fn arb(v: &str) -> String {
    v.trim().replace(' ', "_")
}

/// A utility to write, and the group it belongs to.
#[derive(Clone, Debug, PartialEq)]
pub struct Utility {
    pub class: String,
    pub group: String,
}

fn u(class: impl Into<String>, group: &str) -> Utility {
    Utility { class: class.into(), group: group.to_string() }
}

/// The groups a group replaces too (`p` sets all sides, so `px-2` goes).
pub fn covers(group: &str) -> Vec<&'static str> {
    match group {
        "p" => vec!["p", "px", "py", "pt", "pr", "pb", "pl", "ps", "pe"],
        "px" => vec!["px", "pl", "pr", "ps", "pe"],
        "py" => vec!["py", "pt", "pb"],
        "m" => vec!["m", "mx", "my", "mt", "mr", "mb", "ml", "ms", "me"],
        "mx" => vec!["mx", "ml", "mr", "ms", "me"],
        "my" => vec!["my", "mt", "mb"],
        "gap" => vec!["gap", "gap-x", "gap-y"],
        "rounded" => vec!["rounded", "rounded-t", "rounded-r", "rounded-b", "rounded-l", "rounded-tl", "rounded-tr", "rounded-bl", "rounded-br"],
        "size" => vec!["size", "w", "h"],
        _ => vec![],
    }
}

/// Utilities that say `prop: value` (a shorthand may give several), or an arbitrary property
/// `[prop:value]` when no utility does.
pub fn map_style(prop: &str, value: &str, theme: &Theme) -> Vec<Utility> {
    let prop = prop.trim().to_ascii_lowercase();
    let v = value.trim();
    let side = |p: &str| -> Option<&'static str> {
        Some(match p {
            "top" => "t",
            "right" => "r",
            "bottom" => "b",
            "left" => "l",
            "inline-start" => "s",
            "inline-end" => "e",
            _ => return None,
        })
    };
    let spaced = |pre: &str, group: &str, v: &str| -> Utility {
        if v == "auto" && (pre.starts_with('m')) {
            return u(format!("{pre}-auto"), group);
        }
        match px_of(v) {
            Some(px) => {
                let neg = px < 0.0 && pre.starts_with('m');
                match spacing_step(px.abs()) {
                    Some(s) => u(format!("{}{pre}-{s}", if neg { "-" } else { "" }), group),
                    None => u(format!("{pre}-[{}]", arb(v)), group),
                }
            }
            None => u(format!("{pre}-[{}]", arb(v)), group),
        }
    };
    let fallback = || vec![u(format!("[{prop}:{}]", arb(v)), &format!("prop:{prop}"))];
    if v.is_empty() {
        return vec![];
    }
    match prop.as_str() {
        "padding" | "margin" => {
            let p = &prop[..1];
            let parts: Vec<&str> = v.split_whitespace().collect();
            match parts.len() {
                1 => vec![spaced(p, p, parts[0])],
                2 => vec![spaced(&format!("{p}y"), &format!("{p}y"), parts[0]), spaced(&format!("{p}x"), &format!("{p}x"), parts[1])],
                3 => vec![spaced(&format!("{p}t"), &format!("{p}t"), parts[0]), spaced(&format!("{p}x"), &format!("{p}x"), parts[1]), spaced(&format!("{p}b"), &format!("{p}b"), parts[2])],
                4 => ["t", "r", "b", "l"].iter().zip(parts).map(|(s, x)| spaced(&format!("{p}{s}"), &format!("{p}{s}"), x)).collect(),
                _ => fallback(),
            }
        }
        "padding-inline" | "margin-inline" => vec![spaced(&format!("{}x", &prop[..1]), &format!("{}x", &prop[..1]), v)],
        "padding-block" | "margin-block" => vec![spaced(&format!("{}y", &prop[..1]), &format!("{}y", &prop[..1]), v)],
        p if p.starts_with("padding-") || p.starts_with("margin-") => {
            let (kind, s) = p.split_once('-').unwrap_or(("", ""));
            match side(s) {
                Some(sd) => {
                    let pre = format!("{}{sd}", &kind[..1]);
                    vec![spaced(&pre, &pre, v)]
                }
                None => fallback(),
            }
        }
        "gap" => {
            let parts: Vec<&str> = v.split_whitespace().collect();
            if parts.len() == 2 {
                vec![spaced("gap-y", "gap-y", parts[0]), spaced("gap-x", "gap-x", parts[1])]
            } else {
                vec![spaced("gap", "gap", v)]
            }
        }
        "row-gap" => vec![spaced("gap-y", "gap-y", v)],
        "column-gap" => vec![spaced("gap-x", "gap-x", v)],
        "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height" => {
            let pre = match prop.as_str() {
                "width" => "w",
                "height" => "h",
                "min-width" => "min-w",
                "min-height" => "min-h",
                "max-width" => "max-w",
                _ => "max-h",
            };
            vec![size_utility(pre, v)]
        }
        "color" => vec![color_utility("text", "text-color", v, theme)],
        "background-color" => vec![color_utility("bg", "bg-color", v, theme)],
        "background" if parse_color(v).is_some() || v.starts_with("var(--color-") => vec![color_utility("bg", "bg-color", v, theme)],
        "border-color" => vec![color_utility("border", "border-color", v, theme)],
        "border-radius" => vec![radius_utility(v, theme)],
        "font-size" => match px_of(v) {
            Some(px) => {
                let name = [(12.0, "xs"), (14.0, "sm"), (16.0, "base"), (18.0, "lg"), (20.0, "xl"), (24.0, "2xl"), (30.0, "3xl"), (36.0, "4xl"), (48.0, "5xl"), (60.0, "6xl"), (72.0, "7xl"), (96.0, "8xl"), (128.0, "9xl")].iter().find(|(p, _)| (p - px).abs() < 0.01).map(|x| x.1);
                vec![u(name.map_or_else(|| format!("text-[{}]", arb(v)), |n| format!("text-{n}")), "text-size")]
            }
            None => vec![u(format!("text-[length:{}]", arb(v)), "text-size")],
        },
        "font-weight" => {
            let name = match v {
                "100" => "thin",
                "200" => "extralight",
                "300" => "light",
                "400" | "normal" => "normal",
                "500" => "medium",
                "600" => "semibold",
                "700" | "bold" => "bold",
                "800" => "extrabold",
                "900" => "black",
                _ => "",
            };
            vec![u(if name.is_empty() { format!("font-[{}]", arb(v)) } else { format!("font-{name}") }, "font-weight")]
        }
        "opacity" => match v.parse::<f64>() {
            Ok(x) if (0.0..=1.0).contains(&x) && ((x * 100.0) - (x * 100.0).round()).abs() < 1e-6 => vec![u(format!("opacity-{}", (x * 100.0).round() as i64), "opacity")],
            _ => vec![u(format!("opacity-[{}]", arb(v)), "opacity")],
        },
        "flex-direction" => match v {
            "row" => vec![u("flex-row", "flex-dir")],
            "row-reverse" => vec![u("flex-row-reverse", "flex-dir")],
            "column" => vec![u("flex-col", "flex-dir")],
            "column-reverse" => vec![u("flex-col-reverse", "flex-dir")],
            _ => fallback(),
        },
        "align-items" => match v {
            "flex-start" | "start" => vec![u("items-start", "items")],
            "flex-end" | "end" => vec![u("items-end", "items")],
            "center" | "stretch" | "baseline" => vec![u(format!("items-{v}"), "items")],
            _ => fallback(),
        },
        "justify-content" => match v {
            "flex-start" | "start" => vec![u("justify-start", "justify")],
            "flex-end" | "end" => vec![u("justify-end", "justify")],
            "center" | "stretch" | "normal" => vec![u(format!("justify-{v}"), "justify")],
            "space-between" => vec![u("justify-between", "justify")],
            "space-around" => vec![u("justify-around", "justify")],
            "space-evenly" => vec![u("justify-evenly", "justify")],
            _ => fallback(),
        },
        "display" => match v {
            "none" => vec![u("hidden", "display")],
            "block" | "inline-block" | "inline" | "flex" | "inline-flex" | "grid" | "inline-grid" | "contents" | "table" | "flow-root" => vec![u(v, "display")],
            _ => fallback(),
        },
        "text-align" => match v {
            "left" | "center" | "right" | "justify" | "start" | "end" => vec![u(format!("text-{v}"), "text-align")],
            _ => fallback(),
        },
        "grid-template-columns" => {
            let n = v.strip_prefix("repeat(").and_then(|r| r.split(',').next()).and_then(|n| n.trim().parse::<u32>().ok());
            match (n, v.contains("minmax(0, 1fr)") || v.contains("minmax(0,1fr)")) {
                (Some(n), true) if (1..=12).contains(&n) => vec![u(format!("grid-cols-{n}"), "grid-cols")],
                _ => vec![u(format!("grid-cols-[{}]", arb(v)), "grid-cols")],
            }
        }
        _ => fallback(),
    }
}

fn size_utility(pre: &str, v: &str) -> Utility {
    let group = pre;
    match v {
        "auto" => return u(format!("{pre}-auto"), group),
        "100%" => return u(format!("{pre}-full"), group),
        "fit-content" => return u(format!("{pre}-fit"), group),
        "min-content" => return u(format!("{pre}-min"), group),
        "max-content" => return u(format!("{pre}-max"), group),
        "100vw" if pre.ends_with('w') => return u(format!("{pre}-screen"), group),
        "100vh" if pre.ends_with('h') => return u(format!("{pre}-screen"), group),
        "none" if pre.starts_with("max") => return u(format!("{pre}-none"), group),
        _ => {}
    }
    if let Some(p) = v.strip_suffix('%').and_then(|p| p.parse::<f64>().ok()) {
        for (n, d) in [(1, 2), (1, 3), (2, 3), (1, 4), (3, 4), (1, 5), (2, 5), (3, 5), (4, 5), (1, 6), (5, 6)] {
            if (p - f64::from(n) / f64::from(d) * 100.0).abs() < 0.02 {
                return u(format!("{pre}-{n}/{d}"), group);
            }
        }
        return u(format!("{pre}-[{}%]", num(p)), group);
    }
    match px_of(v).and_then(spacing_step) {
        Some(s) if !pre.starts_with("max") || false => u(format!("{pre}-{s}"), group),
        Some(s) => u(format!("{pre}-{s}"), group),
        None => u(format!("{pre}-[{}]", arb(v)), group),
    }
}

/// `text-brand`, `bg-[#16181d]`, ... for a colour value.
fn color_utility(prefix: &str, group: &str, v: &str, theme: &Theme) -> Utility {
    if let Some(name) = v.strip_prefix("var(--color-").and_then(|r| r.strip_suffix(')')) {
        return u(format!("{prefix}-{name}"), group);
    }
    if v.eq_ignore_ascii_case("currentcolor") {
        return u(format!("{prefix}-current"), group);
    }
    if let Some(c) = parse_color(v) {
        if let Some(n) = theme.color_name(c) {
            return u(format!("{prefix}-{n}"), group);
        }
        if (c.a - 1.0).abs() < 0.002 && (c.r, c.g, c.b) == (255, 255, 255) {
            return u(format!("{prefix}-white"), group);
        }
        if (c.a - 1.0).abs() < 0.002 && (c.r, c.g, c.b) == (0, 0, 0) {
            return u(format!("{prefix}-black"), group);
        }
        if c.a < 0.002 {
            return u(format!("{prefix}-transparent"), group);
        }
        return u(format!("{prefix}-[{}]", c.hex()), group);
    }
    // Other colour syntaxes (oklch, hsl, color-mix): an arbitrary value keeps them exact.
    u(format!("{prefix}-[{}]", arb(v)), group)
}

fn radius_utility(v: &str, theme: &Theme) -> Utility {
    let Some(px) = px_of(v) else {
        return u(format!("rounded-[{}]", arb(v)), "rounded");
    };
    if let Some((n, _)) = theme.radii.iter().find(|(_, r)| (r - px).abs() < 0.01) {
        return u(format!("rounded-{n}"), "rounded");
    }
    let name = [(0.0, "none"), (2.0, "xs"), (4.0, "sm"), (6.0, "md"), (8.0, "lg"), (12.0, "xl"), (16.0, "2xl"), (24.0, "3xl"), (32.0, "4xl")].iter().find(|(p, _)| (p - px).abs() < 0.01).map(|x| x.1);
    if px >= 9999.0 {
        return u("rounded-full", "rounded");
    }
    u(name.map_or_else(|| format!("rounded-[{}]", arb(v)), |n| format!("rounded-{n}")), "rounded")
}

/// Splits `dark:hover:p-4` into (`dark:hover:`, `p-4`).
pub fn split_variant(token: &str) -> (&str, &str) {
    // A `:` inside `[...]` is not a variant separator.
    let mut depth = 0;
    let mut last = 0;
    for (i, c) in token.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            ':' if depth == 0 => last = i + 1,
            _ => {}
        }
    }
    token.split_at(last)
}

const SIZES: [&str; 13] = ["xs", "sm", "base", "lg", "xl", "2xl", "3xl", "4xl", "5xl", "6xl", "7xl", "8xl", "9xl"];
const WEIGHTS: [&str; 9] = ["thin", "extralight", "light", "normal", "medium", "semibold", "bold", "extrabold", "black"];

/// The group of a utility (without variants), or None when it is not one this knows.
pub fn group_of(util: &str) -> Option<String> {
    let u = util.trim_start_matches('!');
    let u = u.strip_prefix('-').unwrap_or(u);
    if u.starts_with('[') && u.ends_with(']') {
        let inner = &u[1..u.len() - 1];
        return inner.split_once(':').map(|(p, _)| format!("prop:{p}"));
    }
    let spaced = ["p", "px", "py", "pt", "pr", "pb", "pl", "ps", "pe", "m", "mx", "my", "mt", "mr", "mb", "ml", "ms", "me", "gap", "gap-x", "gap-y", "w", "h", "min-w", "max-w", "min-h", "max-h", "size"];
    for p in spaced {
        if u.strip_prefix(p).is_some_and(|r| r.starts_with('-')) {
            return Some(p.to_string());
        }
    }
    if let Some(r) = u.strip_prefix("text-") {
        let base = r.split('/').next().unwrap_or(r);
        return Some(if SIZES.contains(&base) || (base.starts_with('[') && (base.starts_with("[length:") || ["px]", "rem]", "em]", "%]"].iter().any(|s| base.ends_with(s)))) {
            "text-size".into()
        } else if ["left", "center", "right", "justify", "start", "end"].contains(&base) {
            "text-align".into()
        } else if ["wrap", "nowrap", "balance", "pretty", "ellipsis", "clip", "shadow"].iter().any(|k| base.starts_with(k)) {
            return None;
        } else {
            "text-color".into()
        });
    }
    if let Some(r) = u.strip_prefix("bg-") {
        let kw = ["none", "cover", "contain", "auto", "center", "top", "bottom", "left", "right", "fixed", "local", "scroll", "repeat", "no-repeat", "clip", "origin", "blend", "gradient", "linear", "radial", "conic", "size", "position", "image"];
        if kw.iter().any(|k| r == *k || r.starts_with(&format!("{k}-"))) || r.starts_with("[url") || r.starts_with("[image:") || r.starts_with("[length:") || r.starts_with("[position:") {
            return None;
        }
        return Some("bg-color".into());
    }
    if u == "border" || u.strip_prefix("border-").is_some_and(|r| r.parse::<u32>().is_ok() || (r.starts_with("[") && r.ends_with("px]"))) {
        return Some("border-w".into());
    }
    if let Some(r) = u.strip_prefix("border-") {
        let kw = ["solid", "dashed", "dotted", "double", "hidden", "none", "collapse", "separate", "spacing", "t", "r", "b", "l", "x", "y", "s", "e"];
        if kw.iter().any(|k| r == *k || r.starts_with(&format!("{k}-"))) {
            return None;
        }
        return Some("border-color".into());
    }
    if u == "rounded" {
        return Some("rounded".into());
    }
    if let Some(r) = u.strip_prefix("rounded-") {
        for s in ["tl", "tr", "bl", "br", "ss", "se", "ee", "es", "t", "r", "b", "l", "s", "e"] {
            if r == s || r.starts_with(&format!("{s}-")) {
                return Some(format!("rounded-{s}"));
            }
        }
        return Some("rounded".into());
    }
    if let Some(r) = u.strip_prefix("font-") {
        return Some(if WEIGHTS.contains(&r) || (r.starts_with('[') && r[1..r.len() - 1].parse::<u32>().is_ok()) { "font-weight".into() } else { "font-family".into() });
    }
    if u.starts_with("opacity-") {
        return Some("opacity".into());
    }
    if u.starts_with("leading-") {
        return Some("leading".into());
    }
    if u.starts_with("tracking-") {
        return Some("tracking".into());
    }
    if ["flex-row", "flex-row-reverse", "flex-col", "flex-col-reverse"].contains(&u) {
        return Some("flex-dir".into());
    }
    if u.starts_with("items-") {
        return Some("items".into());
    }
    if u.starts_with("justify-") && !u.starts_with("justify-items") && !u.starts_with("justify-self") {
        return Some("justify".into());
    }
    if ["block", "inline-block", "inline", "flex", "inline-flex", "grid", "inline-grid", "hidden", "contents", "table", "flow-root"].contains(&u) {
        return Some("display".into());
    }
    if u.starts_with("grid-cols-") {
        return Some("grid-cols".into());
    }
    None
}

/// Whether utility group `existing` is replaced by a new utility of group `new`.
pub fn conflicts(new: &str, existing: &str) -> bool {
    new == existing || covers(new).contains(&existing)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(p: &str, v: &str) -> String {
        map_style(p, v, &Theme::default()).iter().map(|u| u.class.clone()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn spacing_and_sizes() {
        assert_eq!(one("padding", "24px"), "p-6");
        assert_eq!(one("padding", "6px"), "p-1.5");
        assert_eq!(one("padding", "13px"), "p-[13px]");
        assert_eq!(one("padding", "8px 16px"), "py-2 px-4");
        assert_eq!(one("padding-left", "1rem"), "pl-4");
        assert_eq!(one("margin-top", "-8px"), "-mt-2");
        assert_eq!(one("margin", "auto"), "m-auto");
        assert_eq!(one("gap", "12px"), "gap-3");
        assert_eq!(one("width", "75px"), "w-[75px]".replace("[75px]", "[75px]"));
        assert_eq!(one("width", "100%"), "w-full");
        assert_eq!(one("width", "50%"), "w-1/2");
        assert_eq!(one("height", "100vh"), "h-screen");
        assert_eq!(one("max-width", "640px"), "max-w-160");
    }

    #[test]
    fn colours_fonts_and_layout() {
        let theme = Theme { colors: vec![("brand".into(), parse_color("#336699").unwrap())], radii: vec![] };
        let m = |p: &str, v: &str| map_style(p, v, &theme)[0].class.clone();
        assert_eq!(m("background-color", "rgb(51, 102, 153)"), "bg-brand");
        assert_eq!(m("color", "#336699"), "text-brand");
        assert_eq!(m("background-color", "rgb(22, 24, 29)"), "bg-[#16181d]");
        assert_eq!(m("background-color", "rgba(0, 0, 0, 0.5)"), "bg-[#00000080]");
        assert_eq!(m("color", "#fff"), "text-white");
        assert_eq!(m("color", "var(--color-brand)"), "text-brand");
        assert_eq!(m("border-radius", "8px"), "rounded-lg");
        assert_eq!(m("border-radius", "9999px"), "rounded-full");
        assert_eq!(m("font-size", "14px"), "text-sm");
        assert_eq!(m("font-size", "15px"), "text-[15px]");
        assert_eq!(m("font-weight", "600"), "font-semibold");
        assert_eq!(m("opacity", "0.5"), "opacity-50");
        assert_eq!(m("flex-direction", "column"), "flex-col");
        assert_eq!(m("align-items", "center"), "items-center");
        assert_eq!(m("justify-content", "space-between"), "justify-between");
        assert_eq!(m("display", "none"), "hidden");
        assert_eq!(m("box-shadow", "0 1px 2px #000"), "[box-shadow:0_1px_2px_#000]");
    }

    #[test]
    fn groups_and_conflicts() {
        assert_eq!(group_of("p-4").as_deref(), Some("p"));
        assert_eq!(group_of("-mt-2").as_deref(), Some("mt"));
        assert_eq!(group_of("max-w-lg").as_deref(), Some("max-w"));
        assert_eq!(group_of("text-sm").as_deref(), Some("text-size"));
        assert_eq!(group_of("text-[14px]").as_deref(), Some("text-size"));
        assert_eq!(group_of("text-brand").as_deref(), Some("text-color"));
        assert_eq!(group_of("text-center").as_deref(), Some("text-align"));
        assert_eq!(group_of("bg-[#fff]").as_deref(), Some("bg-color"));
        assert_eq!(group_of("bg-cover"), None);
        assert_eq!(group_of("rounded-t-lg").as_deref(), Some("rounded-t"));
        assert_eq!(group_of("font-bold").as_deref(), Some("font-weight"));
        assert_eq!(group_of("font-sans").as_deref(), Some("font-family"));
        assert!(conflicts("p", "px") && conflicts("p", "p") && !conflicts("px", "p") && !conflicts("pt", "pb"));
        assert_eq!(split_variant("dark:hover:p-4"), ("dark:hover:", "p-4"));
        assert_eq!(split_variant("bg-[url(a:b)]"), ("", "bg-[url(a:b)]"));
    }
}
