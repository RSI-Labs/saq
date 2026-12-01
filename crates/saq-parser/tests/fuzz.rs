use saq_parser::parse;

fn next(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(2862933555777941757)
        .wrapping_add(3037000493);
    *state
}

#[test]
fn parser_is_total_on_random_tokens() {
    let alphabet: Vec<&str> = vec![
        "module",
        "import",
        "export",
        "struct",
        "enum",
        "trait",
        "impl",
        "fn",
        "let",
        "mut",
        "if",
        "else",
        "while",
        "for",
        "in",
        "match",
        "return",
        "break",
        "continue",
        "async",
        "await",
        "effect",
        "contract",
        "requires",
        "ensures",
        "unsafe",
        "extern",
        "type",
        "where",
        "dyn",
        "self",
        "Self",
        "true",
        "false",
        "pure",
        "i64",
        "string",
        "x",
        "y",
        "A",
        "B",
        "0",
        "1",
        ";",
        ",",
        ":",
        ".",
        "::",
        "(",
        ")",
        "[",
        "]",
        "{",
        "}",
        "->",
        "=>",
        "=",
        "==",
        "!=",
        "<",
        ">",
        "+",
        "-",
        "*",
        "/",
        "&",
        "|",
        "!",
        "@",
        "\"text\"",
        "'a'",
        "// comment\n",
        "/* block */",
    ];
    let mut state = 0x1234_5678_9abc_def0u64;
    for _ in 0..1500 {
        let length = (next(&mut state) % 60) as usize;
        let mut source = String::new();
        for _ in 0..length {
            let index = (next(&mut state) as usize) % alphabet.len();
            source.push_str(alphabet[index]);
            source.push(' ');
        }
        let _ = parse(&source);
    }
}

#[test]
fn parser_handles_mutated_valid_sources() {
    let base = r#"
module m;
struct Point { x: i64; y: i64; }
enum Status { Idle, Value(i64), }
trait Run { fn run(self: &Self) -> i64; }
impl Run for Point { fn run(self: &Point) -> i64 effect pure { return self.x; } }
fn main() -> i64 {
    let mut p = Point { x: 1, y: 2 };
    for i in 0i64..10i64 { p.x += i; }
    match Status.Value(p.x) { Status.Idle => {}, Status.Value(v) => { print(v); }, }
    return 0;
}
"#;
    for cut in 0..base.len().min(600) {
        let mut source = base[..cut].to_string();
        source.push('}');
        let _ = parse(&source);
    }
}
