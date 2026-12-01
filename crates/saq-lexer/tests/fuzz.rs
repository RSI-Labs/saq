use saq_lexer::{lex, TokenKind};

fn next(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *state
}

#[test]
fn random_bytes_never_panic() {
    let alphabet: Vec<char> = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_+-*/%&|^!~=<>?:;,.()[]{}'\"\\ \n\t@#".chars().collect();
    let mut state = 0x5eed_cafe_dead_beefu64;
    for _ in 0..2000 {
        let length = (next(&mut state) % 160) as usize;
        let mut source = String::new();
        for _ in 0..length {
            let index = (next(&mut state) as usize) % alphabet.len();
            source.push(alphabet[index]);
        }
        let output = lex(&source);
        assert_eq!(
            output.tokens.last().map(|token| &token.kind),
            Some(&TokenKind::Eof),
            "source: {source:?}"
        );
    }
}

#[test]
fn token_corpus_never_panics() {
    let corpus = [
        "let x = 1;",
        "fn f<T: Trait>(x: &mut [i64; 4]) -> ! { return x[0]; }",
        "match x { A => 1, B(v) => v, }",
        "async fn f() -> Task<i64> { await g(); }",
        "\"\\u{1F600}\" 'a' 0xFF 0b1010 1e-9 1.0f64",
        "contract { requires x != 0; ensures result == old(x) + 1; }",
        "/* nested /* comment */ */ // line",
        "extern \"C\" { fn puts(value: *u8) -> i32; }",
        "0..10 0..=10 ..=",
        "@inline @abi(frozen) struct S { x: i64; }",
        "",
    ];
    for source in corpus {
        let _ = lex(source);
    }
}
