use saq_fmt::format_source;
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
