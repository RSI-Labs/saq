use saq_doc::render_module;

#[test]
fn renders_items_grouped_with_doc_comments() {
    let source = r#"module docs.demo;
/// Adds one to a value.
export fn add_one(value: i64) -> i64 effect pure {
    return value + 1;
}
/// A pair of values.
export struct Pair<T> {
    first: T;
    second: T;
}
/// Selects one of two states.
enum State {
    Ready,
    Waiting,
}
type Number = i64;
const LIMIT: i64 = 10;
"#;
    let markdown = render_module(source).expect("render");
    assert!(markdown.starts_with("# `docs.demo`\n"));
    assert!(markdown.contains("## Functions"));
    assert!(markdown.contains("### `fn add_one(value: i64) -> i64 effect pure`"));
    assert!(markdown.contains("> Adds one to a value."));
    assert!(markdown.contains("### `struct Pair<T>`"));
    assert!(markdown.contains("Exported."));
    assert!(markdown.contains("## Structs"));
    assert!(markdown.contains("## Enums"));
    assert!(markdown.contains("### `enum State`"));
    assert!(markdown.contains("## Type aliases"));
    assert!(markdown.contains("### `type Number = i64`"));
    assert!(markdown.contains("## Constants"));
    assert!(markdown.contains("### `const LIMIT: i64 = 10`"));
}

#[test]
fn empty_and_malformed_input() {
    let markdown = render_module("module empty.demo;\n").expect("render");
    assert!(markdown.contains("# `empty.demo`"));
    assert!(markdown.contains("_No documented items._"));
    assert!(render_module("module broken; fn").is_ok());
}

#[test]
fn all_conformance_cases_render() {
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
        let markdown =
            render_module(&source).unwrap_or_else(|errors| panic!("{file:?}: {errors:?}"));
        assert!(markdown.starts_with("# `"), "{file:?}: {markdown}");
    }
}
