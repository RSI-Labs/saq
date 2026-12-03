use saq_fmt::{format_source, FormatOptions};
use saq_parser::parse_file;

fn assert_parses(source: &str) {
    let output = parse_file("format.saq", source);
    assert!(output.errors.is_empty(), "{:?}\n{source}", output.errors);
}

#[test]
fn formats_and_is_idempotent() {
    let source = r#"module test.fmt;
struct Pair<T> { value:T; }
fn make<T>(value:T)->Pair<T>{return Pair{value:value};}
fn main()->i64{let p=make(7i64);if p.value>0{print(p.value);}print("\n");return 0;}
"#;
    let once = format_source(source).expect("format");
    assert_parses(&once);
    assert!(once.contains("fn make<T>(value: T) -> Pair<T> {"));
    assert!(once.contains("    if p.value > 0 {"));
    let twice = format_source(&once).expect("format twice");
    assert_eq!(once, twice);
}

#[test]
fn preserves_doc_comments() {
    let source = "module test.doc;\n/// A documented value.\nfn value() -> i64 { 1 }\n";
    let formatted = format_source(source).expect("format");
    assert!(formatted.contains("/// A documented value."));
    assert_parses(&formatted);
    assert_eq!(formatted, format_source(&formatted).unwrap());
}

#[test]
fn all_conformance_cases_round_trip_and_idempotent() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cases");
    let mut files = std::fs::read_dir(&root)
        .expect("tests/cases")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|extension| extension.to_str()) == Some("saq"))
        .collect::<Vec<_>>();
    files.sort();
    assert!(!files.is_empty());
    for file in files {
        let source = std::fs::read_to_string(&file).expect("read case");
        let once = format_source(&source).unwrap_or_else(|errors| panic!("{file:?}: {errors:?}"));
        assert_parses(&once);
        let twice = format_source(&once).unwrap();
        assert_eq!(twice, once, "not idempotent: {file:?}");
    }
}

#[test]
fn formatter_options_are_idempotent() {
    let source = "module test.options;\nfn main()->i64{let x=1;if x>0{print(x);}return 0;}\n";
    let options = saq_fmt::FormatOptions {
        indent_width: 2,
        use_tabs: false,
        line_ending: saq_fmt::LineEnding::Crlf,
        final_newline: false,
        max_width: 0,
    };
    let once = saq_fmt::format_source_with_options(source, &options).unwrap();
    assert!(once.contains("\r\n"), "{once:?}");
    assert!(once.contains("  let x"), "{once:?}");
    assert!(!once.ends_with('\n'), "{once:?}");
    assert_parses(&once);
    let twice = saq_fmt::format_source_with_options(&once, &options).unwrap();
    assert_eq!(once, twice);

    let tabbed = saq_fmt::FormatOptions {
        use_tabs: true,
        final_newline: true,
        ..options
    };
    let tabbed = saq_fmt::format_source_with_options(source, &tabbed).unwrap();
    assert!(tabbed.contains("\tlet x"), "{tabbed:?}");
    assert!(tabbed.ends_with('\n'));
    assert_eq!(
        tabbed,
        saq_fmt::format_source_with_options(
            &tabbed,
            &FormatOptions {
                use_tabs: true,
                final_newline: true,
                ..options
            }
        )
        .unwrap()
    );
}

#[test]
fn wraps_long_lines_and_is_idempotent() {
    let source = "module test.wrap;\nfn long_name(alpha: i64, beta: i64, gamma: i64, delta: i64, epsilon: i64) -> i64 { return alpha + beta + gamma + delta + epsilon; }\n";
    let options = FormatOptions {
        max_width: 52,
        ..Default::default()
    };
    let once = saq_fmt::format_source_with_options(source, &options).unwrap();
    assert!(
        once.lines().all(|line| line.chars().count() <= 52),
        "{once}"
    );
    assert!(once.contains(",\n"), "{once}");
    assert_parses(&once);
    let twice = saq_fmt::format_source_with_options(&once, &options).unwrap();
    assert_eq!(once, twice);

    let disabled = FormatOptions {
        max_width: 0,
        ..Default::default()
    };
    let unwrapped = saq_fmt::format_source_with_options(source, &disabled).unwrap();
    assert!(
        unwrapped.contains("alpha: i64, beta: i64, gamma: i64, delta: i64, epsilon: i64)"),
        "{unwrapped}"
    );
    assert!(!unwrapped.contains(",\n"), "{unwrapped}");
}

#[test]
fn wrapping_never_splits_string_or_char_literals() {
    let source = "module test.wrap_literals;\nfn main()->i64{print(\"alpha + beta + gamma + delta + epsilon + zeta + eta + theta + iota + kappa\", 1);let comma=',';return 0;}\n";
    let options = FormatOptions {
        max_width: 40,
        ..Default::default()
    };
    let once = saq_fmt::format_source_with_options(source, &options).unwrap();
    assert!(
        once.contains(
            "\"alpha + beta + gamma + delta + epsilon + zeta + eta + theta + iota + kappa\""
        ),
        "{once}"
    );
    assert!(once.contains("','"), "{once}");
    assert_parses(&once);
    assert_eq!(
        once,
        saq_fmt::format_source_with_options(&once, &options).unwrap()
    );
}
