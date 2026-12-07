use std::ops::Deref;
use std::str::FromStr;

use style::servo_arc::Arc as ServoArc;
use style::stylesheets::UrlExtraData;
use url::{Position, Url};

pub(crate) type UrlQueryEncoder = std::sync::Arc<dyn Fn(&str) -> Vec<u8> + Send + Sync>;

/// Resolves `raw` against `base` using `encoder` (if any) for URL query encoding.
pub(crate) fn resolve_with_encoder(base: &Url, raw: &str, encoder: Option<&UrlQueryEncoder>) -> Option<Url> {
    match encoder {
        Some(enc) => {
            let override_fn: &dyn Fn(&str) -> std::borrow::Cow<'_, [u8]> =
                &|q| std::borrow::Cow::Owned(enc(q));
            Url::options().base_url(Some(base)).encoding_override(Some(override_fn)).parse(raw).ok()
        }
        None => base.join(raw).ok(),
    }
}

#[derive(Clone)]
pub(crate) struct DocumentUrl {
    base_url: ServoArc<Url>,
}

impl DocumentUrl {
    /// Create a stylo `UrlExtraData` from the URL
    pub(crate) fn url_extra_data(&self) -> UrlExtraData {
        UrlExtraData(ServoArc::clone(&self.base_url))
    }

    /// pyro: the URL data the document's own CSS (inline sheets, style attributes) is parsed
    /// with: a `url()` whose referrer is this very object (by identity, never by URL) was written
    /// in the document, not in an external sheet that happens to have the same URL.
    pub(crate) fn inline_url_data(&self) -> &ServoArc<Url> {
        &self.base_url
    }

    pub(crate) fn resolve_relative(&self, raw: &str) -> Option<url::Url> {
        self.resolve_relative_with(raw, None)
    }

    pub(crate) fn resolve_relative_with(&self, raw: &str, encoder: Option<&UrlQueryEncoder>) -> Option<url::Url> {
        // Dioxus `asset!()` paths are absolute filesystem paths when not bundled. On Windows
        // these start with a drive letter (`C:\...`), which URL parsing reads as a `c:` scheme.
        if cfg!(windows)
            && let Some(path) = windows_absolute_path_as_url_path(raw)
        {
            return resolve_with_encoder(&self.base_url, &path, encoder);
        }
        resolve_with_encoder(&self.base_url, raw, encoder)
    }

    /// Returns `true` if `other` refers to the same document as this URL, i.e. it is
    /// identical to this URL except (possibly) for the fragment (`#...`) component.
    ///
    /// This is used to decide whether following a link should perform in-page fragment
    /// navigation (scrolling) rather than a full navigation.
    pub(crate) fn is_same_document(&self, other: &Url) -> bool {
        let this: &Url = &self.base_url;
        this[..Position::AfterQuery] == other[..Position::AfterQuery]
    }
}

impl Default for DocumentUrl {
    fn default() -> Self {
        Self::from_str("data:text/css;charset=utf-8;base64,").unwrap()
    }
}
impl FromStr for DocumentUrl {
    type Err = <Url as FromStr>::Err;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let base_url = ServoArc::new(Url::parse(s)?);
        Ok(Self { base_url })
    }
}
impl From<Url> for DocumentUrl {
    fn from(base_url: Url) -> Self {
        Self {
            base_url: ServoArc::new(base_url),
        }
    }
}
impl From<ServoArc<Url>> for DocumentUrl {
    fn from(base_url: ServoArc<Url>) -> Self {
        Self { base_url }
    }
}
impl Deref for DocumentUrl {
    type Target = Url;
    fn deref(&self) -> &Self::Target {
        &self.base_url
    }
}

/// Converts a Windows absolute path (`C:\foo\bar` or `C:/foo/bar`) to an absolute URL path
/// (`/C:/foo/bar`), as used in `file:` URLs.
fn windows_absolute_path_as_url_path(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let is_windows_path = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    is_windows_path.then(|| format!("/{}", raw.replace('\\', "/")))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn resolves_windows_absolute_paths() {
        let dioxus: DocumentUrl = "dioxus://index.html".parse().unwrap();
        assert_eq!(
            dioxus
                .resolve_relative(r"C:\Users\me\My App\assets\style.css")
                .unwrap()
                .as_str(),
            "dioxus://index.html/C:/Users/me/My%20App/assets/style.css"
        );

        let file: DocumentUrl = "file:///C:/Users/me/page.html".parse().unwrap();
        assert_eq!(
            file.resolve_relative("D:/assets/style.css")
                .unwrap()
                .as_str(),
            "file:///D:/assets/style.css"
        );

        assert_eq!(
            dioxus
                .resolve_relative("mailto:me@example.com")
                .unwrap()
                .as_str(),
            "mailto:me@example.com"
        );
    }
}
