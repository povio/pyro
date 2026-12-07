//! XPath 1.0 lexer (XPath §3.7), ported from upstream
//! src/browser/xpath/Tokenizer.zig. Unlike upstream (which mirrors a lenient
//! JS polyfill), unknown characters and unterminated literals are syntax
//! errors, as in browsers. Operator names (`and`/`or`/`div`/`mod`) and `*`
//! are lexed as plain names/stars; the parser disambiguates them by position.

use super::XPathError;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Tok {
    /// String literal, quotes stripped (XPath literals have no escapes).
    Literal(String),
    Number(f64),
    /// NCName or QName (`prefix:local`).
    Name(String),
    /// `prefix:*`.
    PrefixStar(String),
    /// `$name`.
    Var(String),
    Slash,
    DoubleSlash,
    Dot,
    DoubleDot,
    At,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Pipe,
    Eq,
    Neq,
    Lt,
    Lte,
    Gt,
    Gte,
    Plus,
    Minus,
    Star,
    DoubleColon,
    Eof,
}

fn is_name_start(c: char) -> bool {
    matches!(
        c,
        'A'..='Z'
            | '_'
            | 'a'..='z'
            | '\u{C0}'..='\u{D6}'
            | '\u{D8}'..='\u{F6}'
            | '\u{F8}'..='\u{2FF}'
            | '\u{370}'..='\u{37D}'
            | '\u{37F}'..='\u{1FFF}'
            | '\u{200C}'..='\u{200D}'
            | '\u{2070}'..='\u{218F}'
            | '\u{2C00}'..='\u{2FEF}'
            | '\u{3001}'..='\u{D7FF}'
            | '\u{F900}'..='\u{FDCF}'
            | '\u{FDF0}'..='\u{FFFD}'
            | '\u{10000}'..='\u{EFFFF}'
    )
}

fn is_name_char(c: char) -> bool {
    is_name_start(c) || c.is_ascii_digit() || c == '-' || c == '.'
}

/// XML whitespace (S production).
pub(crate) fn is_xml_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

fn syntax(src: &str) -> XPathError {
    XPathError::Syntax(format!("The string '{src}' is not a valid XPath expression."))
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
}

impl Lexer<'_> {
    #[inline(always)]
    fn peek_byte(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }
    #[inline(always)]
    fn peek_byte_at(&self, n: usize) -> Option<u8> {
        self.src.as_bytes().get(self.pos + n).copied()
    }
    #[inline]
    fn peek(&self) -> Option<char> {
        let b = *self.src.as_bytes().get(self.pos)?;
        if b < 0x80 {
            Some(b as char)
        } else {
            self.src[self.pos..].chars().next()
        }
    }
    #[inline]
    fn peek_at(&self, n: usize) -> Option<char> {
        let bytes = self.src.as_bytes();
        if n == 1 {
            let b0 = *bytes.get(self.pos)?;
            if b0 < 0x80 {
                let b1 = *bytes.get(self.pos + 1)?;
                if b1 < 0x80 {
                    return Some(b1 as char);
                }
            }
        }
        self.src[self.pos..].chars().nth(n)
    }
    #[inline]
    fn ncname(&mut self) -> &str {
        let start = self.pos;
        let bytes = self.src.as_bytes();
        while self.pos < bytes.len() {
            let b = bytes[self.pos];
            if b < 0x80 {
                if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.' {
                    self.pos += 1;
                } else {
                    break;
                }
            } else if let Some(c) = self.src[self.pos..].chars().next() {
                if is_name_char(c) {
                    self.pos += c.len_utf8();
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        &self.src[start..self.pos]
    }
}

pub(crate) fn tokenize(src: &str) -> Result<Vec<Tok>, XPathError> {
    let mut lx = Lexer { src, pos: 0 };
    let mut out = Vec::with_capacity((src.len() / 2).max(4));
    let bytes = src.as_bytes();
    loop {
        while lx.pos < bytes.len() && matches!(bytes[lx.pos], b' ' | b'\t' | b'\n' | b'\r') {
            lx.pos += 1;
        }
        let Some(b) = lx.peek_byte() else { break };
        let tok = if b < 0x80 {
            let next = lx.peek_byte_at(1);
            match b {
                b'"' | b'\'' => {
                    let start = lx.pos + 1;
                    let end = src[start..].find(b as char).ok_or_else(|| syntax(src))? + start;
                    lx.pos = end + 1;
                    Tok::Literal(src[start..end].to_owned())
                }
                b'0'..=b'9' => number(&mut lx),
                b'.' if next.is_some_and(|n| n.is_ascii_digit()) => number(&mut lx),
                b'.' if next == Some(b'.') => {
                    lx.pos += 2;
                    Tok::DoubleDot
                }
                b'/' if next == Some(b'/') => {
                    lx.pos += 2;
                    Tok::DoubleSlash
                }
                b':' if next == Some(b':') => {
                    lx.pos += 2;
                    Tok::DoubleColon
                }
                b'!' if next == Some(b'=') => {
                    lx.pos += 2;
                    Tok::Neq
                }
                b'<' if next == Some(b'=') => {
                    lx.pos += 2;
                    Tok::Lte
                }
                b'>' if next == Some(b'=') => {
                    lx.pos += 2;
                    Tok::Gte
                }
                b'$' => {
                    lx.pos += 1;
                    if !lx.peek().is_some_and(is_name_start) {
                        return Err(syntax(src));
                    }
                    match qname(&mut lx, src)? {
                        Tok::Name(n) => Tok::Var(n),
                        _ => return Err(syntax(src)),
                    }
                }
                b'A'..=b'Z' | b'a'..=b'z' | b'_' => qname(&mut lx, src)?,
                _ => {
                    let t = match b {
                        b'.' => Tok::Dot,
                        b'/' => Tok::Slash,
                        b'@' => Tok::At,
                        b'(' => Tok::LParen,
                        b')' => Tok::RParen,
                        b'[' => Tok::LBracket,
                        b']' => Tok::RBracket,
                        b',' => Tok::Comma,
                        b'|' => Tok::Pipe,
                        b'=' => Tok::Eq,
                        b'<' => Tok::Lt,
                        b'>' => Tok::Gt,
                        b'+' => Tok::Plus,
                        b'-' => Tok::Minus,
                        b'*' => Tok::Star,
                        _ => return Err(syntax(src)),
                    };
                    lx.pos += 1;
                    t
                }
            }
        } else if let Some(c) = lx.peek() {
            if is_name_start(c) {
                qname(&mut lx, src)?
            } else {
                return Err(syntax(src));
            }
        } else {
            break;
        };
        out.push(tok);
    }
    out.push(Tok::Eof);
    Ok(out)
}

fn number(lx: &mut Lexer<'_>) -> Tok {
    let start = lx.pos;
    let bytes = lx.src.as_bytes();
    while lx.pos < bytes.len() && bytes[lx.pos].is_ascii_digit() {
        lx.pos += 1;
    }
    if lx.pos < bytes.len() && bytes[lx.pos] == b'.' {
        lx.pos += 1;
        while lx.pos < bytes.len() && bytes[lx.pos].is_ascii_digit() {
            lx.pos += 1;
        }
    }
    // `\d+(\.\d*)?` or `\.\d+`: always valid for f64 parsing.
    Tok::Number(lx.src[start..lx.pos].parse().unwrap_or(f64::NAN))
}

/// NCName, `prefix:local` or `prefix:*`. A `::` after the name is the axis
/// separator and stays for the next token.
fn qname(lx: &mut Lexer<'_>, src: &str) -> Result<Tok, XPathError> {
    let first = lx.ncname().to_owned();
    if lx.peek() == Some(':') && lx.peek_at(1) != Some(':') {
        match lx.peek_at(1) {
            Some('*') => {
                lx.pos += 2;
                return Ok(Tok::PrefixStar(first));
            }
            Some(c) if is_name_start(c) => {
                lx.pos += 1;
                let local = lx.ncname();
                return Ok(Tok::Name(format!("{first}:{local}")));
            }
            _ => return Err(syntax(src)),
        }
    }
    Ok(Tok::Name(first))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<Tok> {
        tokenize(s).unwrap()
    }

    #[test]
    fn operators_and_names() {
        assert_eq!(
            toks("//div[@class='x']/p[2]"),
            vec![
                Tok::DoubleSlash,
                Tok::Name("div".into()),
                Tok::LBracket,
                Tok::At,
                Tok::Name("class".into()),
                Tok::Eq,
                Tok::Literal("x".into()),
                Tok::RBracket,
                Tok::Slash,
                Tok::Name("p".into()),
                Tok::LBracket,
                Tok::Number(2.0),
                Tok::RBracket,
                Tok::Eof
            ]
        );
        assert_eq!(
            toks("child::a != .. <= >= ."),
            vec![
                Tok::Name("child".into()),
                Tok::DoubleColon,
                Tok::Name("a".into()),
                Tok::Neq,
                Tok::DoubleDot,
                Tok::Lte,
                Tok::Gte,
                Tok::Dot,
                Tok::Eof
            ]
        );
    }

    #[test]
    fn numbers_literals_qnames() {
        assert_eq!(toks(".5 5. 007")[..3], [Tok::Number(0.5), Tok::Number(5.0), Tok::Number(7.0)]);
        assert_eq!(toks("\"it's\"")[0], Tok::Literal("it's".into()));
        assert_eq!(toks("svg:rect")[0], Tok::Name("svg:rect".into()));
        assert_eq!(toks("svg:*")[0], Tok::PrefixStar("svg".into()));
        assert_eq!(toks("$x")[0], Tok::Var("x".into()));
        assert_eq!(toks("foo-bar.baz")[0], Tok::Name("foo-bar.baz".into()));
        assert_eq!(toks("h-[2.625rem]")[0], Tok::Name("h-".into()));
    }

    #[test]
    fn lexical_errors() {
        assert!(tokenize("'open").is_err());
        assert!(tokenize("a ? b").is_err());
        assert!(tokenize("a:").is_err());
        assert!(tokenize("$").is_err());
    }
}
