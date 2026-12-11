/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The [`@location`][location] at-rule and `:link-to()` matching.
//!
//! [location]: https://wicg.github.io/navigation-api/

use crate::derives::*;
use crate::error_reporting::ContextualParseError;
use crate::parser::ParserContext;
use crate::shared_lock::{SharedRwLockReadGuard, ToCssWithGuard};
use crate::stylesheets::UrlExtraData;
use crate::values::DashedIdent;
use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, Parser, ParserState, QualifiedRuleParser,
    RuleBodyItemParser, RuleBodyParser, SourceLocation, match_ignore_ascii_case,
    serialize_string,
};
use std::fmt::{self, Write};
use style_traits::{CssStringWriter, CssWriter, ParseError, StyleParseErrorKind, ToCss};

/// Descriptors inside a `@location` rule.
#[derive(Clone, Debug, Default, MallocSizeOf, PartialEq, ToShmem)]
pub struct LocationDescriptors {
    /// `pattern: url-pattern("...")`
    pub pattern: Option<String>,
    /// `protocol: "..."`
    pub protocol: Option<String>,
    /// `username: "..."`
    pub username: Option<String>,
    /// `password: "..."`
    pub password: Option<String>,
    /// `hostname: "..."`
    pub hostname: Option<String>,
    /// `port: "..."`
    pub port: Option<String>,
    /// `pathname: "..."`
    pub pathname: Option<String>,
    /// `search: "..."`
    pub search: Option<String>,
    /// `hash: "..."`
    pub hash: Option<String>,
    /// `base-url: "..."`
    pub base_url: Option<String>,
}

/// A `@location` rule:
/// `@location --name { ... }`
#[derive(Clone, Debug, MallocSizeOf, ToShmem)]
pub struct LocationRule {
    /// The `--name` of this `@location` rule.
    pub name: DashedIdent,
    /// The parsed location descriptors.
    pub descriptors: LocationDescriptors,
    /// The stylesheet base URL when the rule was parsed.
    pub url_data: UrlExtraData,
    /// The source location where this rule was defined.
    pub source_location: SourceLocation,
}

impl LocationRule {
    /// Parses a `@location` rule block.
    pub fn parse(
        context: &ParserContext,
        name: DashedIdent,
        input: &mut Parser,
        source_location: SourceLocation,
    ) -> Self {
        let mut descriptors = LocationDescriptors::default();
        let mut parser = LocationDescriptorParser {
            descriptors: &mut descriptors,
        };
        let iter = RuleBodyParser::new(input, &mut parser);
        for declaration in iter {
            if let Err((error, slice, location)) = declaration {
                let error = ContextualParseError::UnsupportedLocationDescriptor(slice, error);
                context.log_css_error(location, error);
            }
        }
        Self {
            name,
            descriptors,
            url_data: context.url_data.clone(),
            source_location,
        }
    }

    fn value_to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: Write,
    {
        let mut wrote = false;
        if let Some(ref pattern) = self.descriptors.pattern {
            dest.write_str("pattern: url-pattern(")?;
            serialize_string(pattern, dest)?;
            dest.write_str(");")?;
            wrote = true;
        }
        let mut write_str_desc = |name: &str, val: Option<&String>| -> fmt::Result {
            if let Some(val) = val {
                if wrote {
                    dest.write_char(' ')?;
                }
                dest.write_str(name)?;
                dest.write_str(": ")?;
                serialize_string(val, dest)?;
                dest.write_char(';')?;
                wrote = true;
            }
            Ok(())
        };
        write_str_desc("protocol", self.descriptors.protocol.as_ref())?;
        write_str_desc("username", self.descriptors.username.as_ref())?;
        write_str_desc("password", self.descriptors.password.as_ref())?;
        write_str_desc("hostname", self.descriptors.hostname.as_ref())?;
        write_str_desc("port", self.descriptors.port.as_ref())?;
        write_str_desc("pathname", self.descriptors.pathname.as_ref())?;
        write_str_desc("search", self.descriptors.search.as_ref())?;
        write_str_desc("hash", self.descriptors.hash.as_ref())?;
        write_str_desc("base-url", self.descriptors.base_url.as_ref())?;
        Ok(())
    }
}

impl ToCssWithGuard for LocationRule {
    fn to_css(&self, _guard: &SharedRwLockReadGuard, dest: &mut CssStringWriter) -> fmt::Result {
        dest.write_str("@location ")?;
        let mut writer = CssWriter::new(dest);
        self.name.to_css(&mut writer)?;
        writer.write_str(" {")?;
        if self.descriptors != LocationDescriptors::default() {
            writer.write_char(' ')?;
            self.value_to_css(&mut writer)?;
        }
        writer.write_str(" }")
    }
}

struct LocationDescriptorParser<'a> {
    descriptors: &'a mut LocationDescriptors,
}

impl<'a, 'i> AtRuleParser<'i> for LocationDescriptorParser<'a> {
    type Prelude = ();
    type AtRule = ();
    type Error = StyleParseErrorKind;
}

impl<'a, 'i> QualifiedRuleParser<'i> for LocationDescriptorParser<'a> {
    type Prelude = ();
    type QualifiedRule = ();
    type Error = StyleParseErrorKind;
}

impl<'a, 'i> RuleBodyItemParser<'i, (), StyleParseErrorKind> for LocationDescriptorParser<'a> {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        false
    }
}

impl<'a, 'i> DeclarationParser<'i> for LocationDescriptorParser<'a> {
    type Declaration = ();
    type Error = StyleParseErrorKind;

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _declaration_start: &ParserState,
    ) -> Result<(), ParseError> {
        match_ignore_ascii_case! { &name,
            "pattern" => {
                input.expect_function_matching("url-pattern")?;
                let pat = input.parse_nested_block(|p| Ok(p.expect_string()?.as_ref().to_owned()))?;
                self.descriptors.pattern = Some(pat);
            },
            "protocol" => {
                self.descriptors.protocol = Some(input.expect_string()?.as_ref().to_owned());
            },
            "username" => {
                self.descriptors.username = Some(input.expect_string()?.as_ref().to_owned());
            },
            "password" => {
                self.descriptors.password = Some(input.expect_string()?.as_ref().to_owned());
            },
            "hostname" => {
                self.descriptors.hostname = Some(input.expect_string()?.as_ref().to_owned());
            },
            "port" => {
                self.descriptors.port = Some(input.expect_string()?.as_ref().to_owned());
            },
            "pathname" => {
                self.descriptors.pathname = Some(input.expect_string()?.as_ref().to_owned());
            },
            "search" => {
                self.descriptors.search = Some(input.expect_string()?.as_ref().to_owned());
            },
            "hash" => {
                self.descriptors.hash = Some(input.expect_string()?.as_ref().to_owned());
            },
            "base-url" => {
                self.descriptors.base_url = Some(input.expect_string()?.as_ref().to_owned());
            },
            _ => return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError)),
        }
        Ok(())
    }
}

/// Match `target` against a raw `url-pattern` string with optional base URL.
#[cfg(feature = "servo")]
pub fn url_matches_pattern_str(
    target: &::url::Url,
    pat: &str,
    base: Option<::url::Url>,
) -> bool {
    let Ok(init) = ::urlpattern::UrlPatternInit::parse_constructor_string::<::regex::Regex>(
        pat,
        base,
    ) else {
        return false;
    };
    let Ok(compiled) = ::urlpattern::UrlPattern::<::regex::Regex>::parse(
        init,
        ::urlpattern::UrlPatternOptions::default(),
    ) else {
        return false;
    };
    compiled
        .test(::urlpattern::UrlPatternMatchInput::Url(target.clone()))
        .unwrap_or(false)
}

/// Match `target` against a parsed [`LocationRule`].
#[cfg(feature = "servo")]
pub fn url_matches_location_rule(target: &::url::Url, rule: &LocationRule) -> bool {
    let sheet_base: &::url::Url = &rule.url_data.0;
    let explicit_base = rule
        .descriptors
        .base_url
        .as_deref()
        .and_then(|s| sheet_base.join(s).ok());
    let init = if let Some(ref pat) = rule.descriptors.pattern {
        let base = explicit_base.or_else(|| Some(sheet_base.clone()));
        let Ok(init) = ::urlpattern::UrlPatternInit::parse_constructor_string::<::regex::Regex>(
            pat,
            base,
        ) else {
            return false;
        };
        init
    } else {
        ::urlpattern::UrlPatternInit {
            protocol: rule.descriptors.protocol.clone(),
            username: rule.descriptors.username.clone(),
            password: rule.descriptors.password.clone(),
            hostname: rule.descriptors.hostname.clone(),
            port: rule.descriptors.port.clone(),
            pathname: rule.descriptors.pathname.clone(),
            search: rule.descriptors.search.clone(),
            hash: rule.descriptors.hash.clone(),
            base_url: explicit_base,
        }
    };
    let Ok(compiled) = ::urlpattern::UrlPattern::<::regex::Regex>::parse(
        init,
        ::urlpattern::UrlPatternOptions::default(),
    ) else {
        return false;
    };
    compiled
        .test(::urlpattern::UrlPatternMatchInput::Url(target.clone()))
        .unwrap_or(false)
}

/// Match `target` against `@location --name` in `cascade_data`.
#[cfg(feature = "servo")]
pub fn url_matches_name(
    target: &::url::Url,
    name: &crate::Atom,
    cascade_data: Option<&crate::stylist::DocumentCascadeData>,
) -> bool {
    let Some(cascade_data) = cascade_data else {
        return false;
    };
    let Some(rule) = cascade_data.lookup_location(name) else {
        return false;
    };
    url_matches_location_rule(target, rule)
}

/// Evaluate `:link-to(...)` matching for a link element.
#[cfg(feature = "servo")]
pub fn matches_link_to(
    href: Option<&str>,
    elem_base: Option<&::url::Url>,
    arg: &crate::selector_parser::LinkToArgument,
    cascade_data: Option<&crate::stylist::DocumentCascadeData>,
) -> bool {
    use crate::selector_parser::LinkToArgument;

    let Some(href) = href else {
        return false;
    };
    let Ok(resolved_href) = (match elem_base {
        Some(base) => base.join(href),
        None => ::url::Url::parse(href),
    }) else {
        return false;
    };

    match arg {
        LinkToArgument::Url(u) => {
            let Ok(target) = (match elem_base {
                Some(base) => base.join(u),
                None => ::url::Url::parse(u),
            }) else {
                return false;
            };
            resolved_href == target
        },
        LinkToArgument::UrlPattern(pat) => {
            url_matches_pattern_str(&resolved_href, pat, elem_base.cloned())
        },
        LinkToArgument::Name(ident) => url_matches_name(&resolved_href, &ident.0, cascade_data),
    }
}
