//! CSS syntax details of declaration lists, pseudo-element arguments and top-level rules
//! (WPT css/css-syntax and css/cssom).
use pyro_dom::cssom::{parse_rules, ParsedRule};
use pyro_dom::stylo::declarations::DeclarationBlock;
use pyro_dom::stylo::{parse_pseudo_arg, PseudoArg};

/// css-syntax "consume a block's contents": a stray `}` starts an item that is no declaration and
/// ends at the next `;` (WPT css/cssom `style-attr-stray-braces.tentative`).
#[test]
fn a_stray_close_brace_drops_the_item_it_starts() {
    assert!(DeclarationBlock::parse("}color: red").is_empty());
    assert_eq!(DeclarationBlock::parse("} color: red; z-index: 1").css_text(), "z-index: 1;");
    assert_eq!(DeclarationBlock::parse("}; z-index: 1").css_text(), "z-index: 1;");
    assert_eq!(DeclarationBlock::parse("z-index: 1; }color: red").css_text(), "z-index: 1;");
    assert_eq!(DeclarationBlock::parse("z-index: 1; }").css_text(), "z-index: 1;");
    assert_eq!(DeclarationBlock::parse("z-index: 1; color: red").css_text(), "z-index: 1; color: red;");
}

/// `getComputedStyle`'s pseudo-element argument is tokenised: a function left open at the end of
/// the input is closed there (WPT css/cssom `getComputedStyle-pseudo-with-argument`).
#[test]
fn highlight_pseudo_argument_may_be_left_open() {
    for text in ["::highlight(name)", "::highlight(name", "::highlight(name\t", "::highlight( name ", "::highlight(\nname", "::highlight( n\\61me )"] {
        assert!(matches!(parse_pseudo_arg(text), PseudoArg::Pseudo(_)), "{text:?}");
    }
    for text in ["::highlight", "::highlight(", "::highlight()", "::highlight(1)", "::highlight($)", "::highlight (name)", "::highlight(name)a", ":highlight(name)", "::before::after", "::marker::before", "::before ::marker"] {
        assert_eq!(parse_pseudo_arg(text), PseudoArg::Invalid, "{text:?}");
    }
    for text in ["::before::marker", "::after::marker", ":before::marker", ":after::marker"] {
        assert!(matches!(parse_pseudo_arg(text), PseudoArg::NestedPseudo(_, _)), "{text:?}");
    }
}

/// csswg-drafts#9336: a top-level rule that opens like a custom property declaration is dropped (WPT
/// css/css-syntax `custom-property-rule-ambiguity`).
#[test]
fn a_top_level_rule_that_looks_like_a_custom_property_is_dropped() {
    let mut namespaces = Vec::new();
    let rules = parse_rules(".a { } --x:hover { } .b { }", &mut namespaces);
    let selectors: Vec<&str> = rules.iter().filter_map(|rule| match rule { ParsedRule::Style { selector, .. } => Some(selector.as_str()), _ => None }).collect();
    assert_eq!(selectors, [".a", ".b"]);
    let rules = parse_rules(".a { } --x:hover { ] } .b { }", &mut namespaces);
    assert_eq!(rules.len(), 2);
}
