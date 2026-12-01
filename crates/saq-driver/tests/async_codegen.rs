use saq_common::CompileOptions;
use saq_driver::{compile_units, SourceUnit};

#[test]
fn nested_await_lowering_produces_multiple_state_machine_resume_labels() {
    let source = r#"
module await_codegen;
async fn value(n: i64) -> i64 effect pure {
    await yield_now();
    return n;
}
async fn truth(n: i64) -> bool effect pure {
    await yield_now();
    return n > 0;
}
async fn main() -> i64 {
    let x = 1 + await value(2) * 3;
    let y = await value(1) + (await value(2));
    let guarded = (await truth(1)) && (await value(3) > 2);
    let skipped = false || await truth(0);
    print(x + y);
    print("\n");
    print(guarded);
    print("\n");
    print(skipped);
    print("\n");
    return 0;
}
"#;
    let options = CompileOptions::default();
    let units = vec![SourceUnit::new("await_codegen.saq", source)];
    let result = compile_units(units, &options);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.unwrap();
    let codegen = saq_codegen::generate(&program, &options);
    assert!(!codegen.has_errors(), "{:?}", codegen.diagnostics);
    let ir = &codegen.ir;
    assert!(ir.contains(".poll(ptr %task)"), "{ir}");
    assert!(ir.contains("switch i32 %state"), "{ir}");
    assert!(ir.matches("await.check.").count() >= 6, "{ir}");
    assert!(ir.contains("saq_task_wait"), "{ir}");
    assert!(ir.contains("saq_task_complete"), "{ir}");
}

#[test]
fn async_for_loops_keep_loop_state_in_the_poll_frame() {
    let source = r#"
module await_for_codegen;
async fn value(n: i64) -> i64 effect pure {
    await yield_now();
    return n;
}
async fn make_array() -> [i64; 3] effect pure {
    await yield_now();
    return [10, 20, 30];
}
async fn main() -> i64 {
    let mut total: i64 = 0;
    for i in await value(0)..await value(3) {
        total += await value(i);
    }
    for item in await make_array() {
        total += await value(item);
    }
    print(total);
    print("\n");
    return 0;
}
"#;
    let options = CompileOptions::default();
    let units = vec![SourceUnit::new("await_for_codegen.saq", source)];
    let result = compile_units(units, &options);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let program = result.program.unwrap();
    let codegen = saq_codegen::generate(&program, &options);
    assert!(!codegen.has_errors(), "{:?}", codegen.diagnostics);
    let ir = &codegen.ir;
    assert!(ir.matches("for.head").count() >= 2, "{ir}");
    assert!(ir.matches("for.step").count() >= 2, "{ir}");
    assert!(ir.matches("await.check.").count() >= 5, "{ir}");
    assert!(ir.contains("switch i32 %state"), "{ir}");
}
