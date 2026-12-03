use saq_common::CompileOptions;
use saq_driver::compile_source;

struct Case {
    name: &'static str,
    source: &'static str,
    expected: &'static str,
}

#[test]
fn static_contract_mode_rejects_false_preconditions() {
    let source = "module m; fn f() -> i64 effect pure contract { requires false; } { return 1; } fn main() -> i64 { return 0; }";
    let mut options = CompileOptions::default();
    options.contracts = saq_common::ContractMode::Static;
    let result = compile_source("test.saq", source, &options);
    assert!(result.has_errors());
    assert!(result
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == "T124"));
}

#[test]
fn diagnostics_are_stable() {
    let cases = [
        Case { name: "type mismatch", source: "module m; fn main() -> i64 { let x: i64 = \"s\"; return 0; }", expected: "T001" },
        Case { name: "bitwise not requires integer", source: "module m; fn main() -> i64 { let x = ~true; return 0; }", expected: "T051" },
        Case { name: "unknown abi policy", source: "module m; @abi(weird) struct S { x: i64; } fn main() -> i64 { return 0; }", expected: "S059" },
        Case { name: "use after move", source: "module m; struct U { s: string; } fn main() -> i64 { let a = U { s: \"x\" }; let b = a; print(a.s); return 0; }", expected: "B001" },
        Case { name: "mutable alias", source: "module m; fn main() -> i64 { let mut x: i64 = 1; let a = &mut x; let b = &x; *a = 2; print(b); return 0; }", expected: "B00" },
        Case { name: "branch return alias merge", source: "module m; fn branch_second(flag: bool, first: &mut i64, second: &mut i64) -> &mut i64 { let mut selected = first; if flag { selected = second; } return selected; } fn main() -> i64 { let mut first: i64 = 1; let mut second: i64 = 2; let selected = branch_second(true, &mut first, &mut second); *selected = 40; second = 42; print(second); print(selected); return 0; }", expected: "B004" },
        Case { name: "loop return alias zero iteration", source: "module m; fn loop_second(first: &mut i64, second: &mut i64) -> &mut i64 { let mut selected = first; let mut index: i64 = 0; while index < 1 { selected = second; index = index + 1; } return selected; } fn main() -> i64 { let mut first: i64 = 1; let mut second: i64 = 2; let selected = loop_second(&mut first, &mut second); *selected = 40; first = 42; print(first); print(selected); return 0; }", expected: "B004" },

        Case { name: "immutable assignment", source: "module m; fn main() -> i64 { let x: i64 = 1; x = 2; return 0; }", expected: "B005" },
        Case { name: "dangling return", source: "module m; fn bad() -> &i64 { let x: i64 = 1; return &x; } fn main() -> i64 { return 0; }", expected: "B009" },
        Case { name: "non-exhaustive match", source: "module m; enum E { A, B } fn main() -> i64 { let e = E.A; match e { E.A => {}, } return 0; }", expected: "T067" },
        Case { name: "unknown variable", source: "module m; fn main() -> i64 { return missing; }", expected: "T022" },
        Case { name: "unknown type", source: "module m; fn main() -> Missing { return 0; }", expected: "S029" },
        Case { name: "public effect", source: "module m; fn helper() -> void effect [io] { print(\"x\"); } export fn public() -> void { helper(); } fn main() -> i64 { return 0; }", expected: "E002" },
        Case { name: "hidden effect", source: "module m; fn helper() -> void effect [io] { print(\"x\"); } fn caller() -> void effect pure { helper(); } fn main() -> i64 { return 0; }", expected: "E001" },
        Case { name: "ffi needs unsafe", source: "module m; extern \"C\" { fn labs(x: i64) -> i64; } fn main() -> i64 { return labs(1); }", expected: "T107" },
        Case { name: "raw deref needs unsafe", source: "module m; fn main() -> i64 { let p = alloc<i64>(); let x = *p; return x; }", expected: "T052" },
        Case { name: "duplicate field", source: "module m; struct P { x: i64; } fn main() -> i64 { let p = P { x: 1, x: 2 }; return 0; }", expected: "T034" },
        Case { name: "argument count", source: "module m; fn f(a: i64) -> i64 { return a; } fn main() -> i64 { return f(); }", expected: "T103" },
        Case { name: "trait bound", source: "module m; trait T { fn f(a: &Self) -> void; } fn g<X: T>(x: X) -> void {} fn main() -> i64 { g(1i64); return 0; }", expected: "T110" },
        Case { name: "result outside contract", source: "module m; fn main() -> i64 { return result; }", expected: "T013" },
        Case { name: "await outside async", source: "module m; async fn f() -> i64 { return 1; } fn main() -> i64 { let x = await f(); return x; }", expected: "T010" },
        Case { name: "question operator", source: "module m; fn main() -> i64 { let x = 1?; return x; }", expected: "P019" },
        Case { name: "tuple", source: "module m; fn main() -> i64 { let x = (1, 2); return 0; }", expected: "P020" },
        Case { name: "missing module", source: "fn main() -> i64 { return 0; }", expected: "P001" },
        Case { name: "break outside loop", source: "module m; fn main() -> i64 { break; return 0; }", expected: "T006" },
        Case { name: "generic inference", source: "module m; fn id<T>(x: T) -> T { return x; } fn main() -> i64 { let x = id(); return 0; }", expected: "T103" },
        Case { name: "array length", source: "module m; fn main() -> i64 { let x: [i64; 2] = [1, 2, 3]; return 0; }", expected: "T118" },
        Case { name: "unknown field", source: "module m; struct P { x: i64; } fn main() -> i64 { let p = P { x: 1 }; return p.y; }", expected: "T044" },
        Case { name: "immutable mutable borrow", source: "module m; fn main() -> i64 { let x: i64 = 1; let y = &mut x; return 0; }", expected: "B011" },
        Case { name: "valid move", source: "module m; struct S { s: string; } fn main() -> i64 { let s = S { s: \"a\" }; match s { _ => {} } return 0; }", expected: "" },
        Case { name: "nested await is supported", source: "module m; async fn f() -> i64 effect pure { return 1; } async fn main() -> i64 { let x = 1 + await f(); return x; }", expected: "" },
        Case { name: "mutable ref across await", source: "module m; async fn f() -> i64 effect pure { return 1; } async fn main() -> i64 { let mut x: i64 = 1; let r = &mut x; await f(); *r = 2; return x; }", expected: "T126" },
        Case { name: "reborrow alias", source: "module m; fn main() -> i64 { let mut x: i64 = 1; let r = &mut x; let s = &mut *r; let t = &mut *r; *s = 2; *t = 3; print(*s); print(*t); return 0; }", expected: "B006" },
        Case { name: "parent used while reborrow live", source: "module m; fn main() -> i64 { let mut x: i64 = 1; let r = &mut x; let s = &mut *r; *s = 2; print(*r); print(*s); return 0; }", expected: "B002" },
        Case { name: "parent write while shared reborrow live", source: "module m; fn main() -> i64 { let mut x: i64 = 1; let r = &mut x; let s = &*r; *r = 2; print(*s); return 0; }", expected: "B004" },
        Case { name: "move while borrowed", source: "module m; struct S { value: i64; } fn main() -> i64 { let s = S { value: 1 }; let r = &s; let moved = s; print(r.value); print(moved.value); return 0; }", expected: "B003" },
        Case { name: "shared reborrow mutable", source: "module m; fn main() -> i64 { let x: i64 = 1; let r = &x; let s = &mut *r; *s = 2; print(*s); return 0; }", expected: "B011" },
        Case { name: "unknown lifetime", source: "module m; fn bad<'a>(value: &'b i64) -> i64 { return *value; } fn main() -> i64 { return 0; }", expected: "S050" },
        Case { name: "unknown return lifetime", source: "module m; fn bad(value: &i64) -> &'a i64 { return value; } fn main() -> i64 { return 0; }", expected: "S050" },
        Case { name: "return lifetime mismatch", source: "module m; fn bad<'a, 'b>(left: &'a i64, right: &'b i64) -> &'a i64 { return right; } fn main() -> i64 { return 0; }", expected: "B014" },
        Case { name: "unknown lifetime bound", source: "module m; fn bad<'a, 'b: 'missing>(value: &'b i64) -> i64 { return *value; } fn main() -> i64 { return 0; }", expected: "S052" },
        Case { name: "lifetime argument arity", source: "module m; struct Pair<'a, 'b> { first: &'a i64; second: &'b i64; } fn bad<'a>(value: Pair<'a>) -> i64 { return *value.first; } fn main() -> i64 { return 0; }", expected: "S051" },
        Case { name: "unknown lifetime argument", source: "module m; struct Borrowed<'a> { value: &'a i64; } fn bad(value: Borrowed<'z>) -> i64 { return *value.value; } fn main() -> i64 { return 0; }", expected: "S050" },
        Case { name: "struct return lifetime mismatch", source: "module m; struct Borrowed<'a> { value: &'a i64; } fn bad<'a, 'b>(value: &'b i64) -> Borrowed<'a> { return Borrowed { value: value }; } fn main() -> i64 { return 0; }", expected: "B014" },
        Case { name: "lifetime bound return", source: "module m; fn good<'a, 'b: 'a>(value: &'b i64) -> &'a i64 { return value; } fn main() -> i64 { return 0; }", expected: "" },
        Case { name: "type parameter lifetime bound", source: "module m; fn keep<'a, T: 'a>(value: &'a T) -> &'a T { return value; } fn positive<'a, 'b: 'a>(x: &'a i64, y: &'b i64) -> i64 { let ry: &'a &'b i64 = &y; let kept = keep(ry); return **kept + *x; } fn main() -> i64 { return 0; }", expected: "" },
        Case { name: "struct type parameter lifetime bound", source: "module m; struct Holder<'a, T: 'a> { value: &'a T; } fn positive<'a, 'b: 'a>(x: &'a i64, y: &'b i64) -> i64 { let holder: Holder<'a, &'b i64> = Holder { value: &y }; return **holder.value + *x; } fn main() -> i64 { return 0; }", expected: "" },
        Case { name: "Rc arity", source: "module m; fn f(value: Rc<i64, i64>) -> i64 { return 0; } fn main() -> i64 { return 0; }", expected: "S056" },
        Case { name: "smart pointer intrinsic mismatch", source: "module m; fn main() -> i64 { let value: Gc<i64> = gc_new(1i64); let reference = rc_get(&value); print(*reference); return 0; }", expected: "T128" },
        Case { name: "Rc use after move", source: "module m; fn main() -> i64 { let value: Rc<i64> = rc_new(1i64); let moved = value; print(rc_count(&value)); return 0; }", expected: "B001" },
        Case { name: "coherent specialized impls", source: "module m; struct Pair<A, B> { left: A; right: B; } trait Label { fn label(self: &Self) -> i64; } impl<T> Label for Pair<T, T> { fn label(self: &Pair<T, T>) -> i64 { return 1; } } impl<A, B> Label for Pair<A, B> { fn label(self: &Pair<A, B>) -> i64 { return 2; } } fn main() -> i64 { let pair = Pair { left: 1, right: 2 }; return pair.label(); }", expected: "" },
        Case { name: "incomparable impl overlap", source: "module m; struct Pair<A, B> { left: A; right: B; } trait Label { fn label(self: &Self) -> i64; } impl<T> Label for Pair<T, i64> { fn label(self: &Pair<T, i64>) -> i64 { return 1; } } impl<U> Label for Pair<U, U> { fn label(self: &Pair<U, U>) -> i64 { return 2; } } fn main() -> i64 { return 0; }", expected: "S057" },
        Case { name: "equivalent blanket impls", source: "module m; trait Label { fn label(self: &Self) -> i64; } impl<T> Label for T { fn label(self: &T) -> i64 { return 1; } } impl<U> Label for U { fn label(self: &U) -> i64 { return 2; } } fn main() -> i64 { return 0; }", expected: "S057" },
        Case { name: "GAT arity mismatch", source: "module m; trait M { type Item<T>; } struct S {} impl M for S { type Item<U, V> = i64; } fn main() -> i64 { return 0; }", expected: "S058" },
        Case { name: "HKT kind mismatch", source: "module m; struct Box<T> { value: T; } fn pass<F<_>, T>(value: F<T>) -> F<T> { return value; } fn main() -> i64 { let boxed = pass<i64, i64>(Box { value: 1i64 }); return 0; }", expected: "T129" },
        Case { name: "HKT unapplied constructor", source: "module m; fn bad<F<_>>(value: F) -> i64 { return 0; } fn main() -> i64 { return 0; }", expected: "T129" },
        Case { name: "dyn HKT constructor kind", source: "module m; trait Mapper<F<_>> { fn map_i64(self: &Self, value: F<i64>) -> F<i64>; } struct Identity {} impl Mapper<Box> for Identity { fn map_i64(self: &Identity, value: Box<i64>) -> Box<i64> { return value; } } struct Box<T> { value: T; } fn main() -> i64 { let identity = Identity {}; let mapper: dyn Mapper<i64> = cast<dyn Mapper<i64>>(&identity); return 0; }", expected: "T129" },
        Case { name: "const GAT arity", source: "module m; trait Buffer { type Array<const N: usize>; } struct Buf {} impl Buffer for Buf { type Array<const N: usize, const M: usize> = [i64; N]; } fn main() -> i64 { return 0; }", expected: "S058" },
        Case { name: "HKT trait constructor kind", source: "module m; trait Mapper<F<_>> { fn map_i64(self: &Self, value: F<i64>) -> F<i64>; } struct Identity {} impl Mapper<i64> for Identity { fn map_i64(self: &Identity, value: i64) -> i64 { return value; } } fn main() -> i64 { return 0; }", expected: "T129" },
        Case { name: "HKT constructor arity", source: "module m; fn bad<F<_>, T>(value: F<T, T>) -> i64 { return 0; } fn main() -> i64 { return 0; }", expected: "T129" },
        Case { name: "non-contiguous upcast missing trait", source: "module m; trait A { fn a(self: &Self) -> i64; } trait B { fn b(self: &Self) -> i64; } trait C { fn c(self: &Self) -> i64; } struct S { value: i64; } impl A for S { fn a(self: &S) -> i64 { return self.value; } } impl B for S { fn b(self: &S) -> i64 { return self.value; } } fn main() -> i64 { let s = S { value: 1 }; let both: dyn A + B = cast<dyn A + B>(&s); let bad: dyn B + C = cast<dyn B + C>(both); return 0; }", expected: "T065" },
        Case { name: "invalid trait-object downcast", source: "module m; trait Base { fn base(self: &Self) -> i64; } trait Child: Base { fn child(self: &Self) -> i64; } struct S { value: i64; } impl Base for S { fn base(self: &S) -> i64 { return self.value; } } impl Child for S { fn child(self: &S) -> i64 { return self.value; } } fn main() -> i64 { let s = S { value: 1 }; let base: dyn Base = cast<dyn Base>(&s); let child: dyn Child = cast<dyn Child>(base); return 0; }", expected: "T065" },
        Case { name: "dyn trait lifetime argument", source: "module m; trait Borrow<'a> { fn borrow(self: &'a Self) -> &'a i64; } struct S { value: i64; } impl<'a> Borrow<'a> for S { fn borrow(self: &'a S) -> &'a i64 { return &self.value; } } fn read<'a>(value: &'a S) -> i64 { let object: dyn Borrow<'a> = cast<dyn Borrow<'a>>(value); let reference = object.borrow(); return *reference; } fn main() -> i64 { return 0; }", expected: "" },
        Case { name: "dyn trait lifetime arity", source: "module m; trait Borrow<'a> { fn borrow(self: &'a Self) -> &'a i64; } fn f<'a, 'b>(value: dyn Borrow<'a, 'b>) -> i64 { return 0; } fn main() -> i64 { return 0; }", expected: "S055" },
        Case { name: "dyn trait unknown lifetime", source: "module m; trait Borrow<'a> { fn borrow(self: &'a Self) -> &'a i64; } fn f(value: dyn Borrow<'z>) -> i64 { return 0; } fn main() -> i64 { return 0; }", expected: "S054" },
        Case { name: "lifetime parameterized trait bound", source: "module m; trait Borrow<'a> { fn borrow(self: &'a Self) -> &'a i64; } struct S { value: i64; } impl<'a> Borrow<'a> for S { fn borrow(self: &'a S) -> &'a i64 { return &self.value; } } fn call<T: for<'a> Borrow<'a>>(value: T) -> i64 { let reference = value.borrow(); return *reference; } fn main() -> i64 { return 0; }", expected: "" },
        Case { name: "trait lifetime argument arity", source: "module m; trait Borrow<'a> { fn borrow(self: &'a Self) -> &'a i64; } struct S { value: i64; } impl<'a, 'b> Borrow<'a, 'b> for S { fn borrow(self: &'a S) -> &'a i64 { return &self.value; } } fn main() -> i64 { return 0; }", expected: "S055" },
        Case { name: "trait bound lifetime arity", source: "module m; trait Borrow<'a> { fn borrow(self: &'a Self) -> &'a i64; } fn call<'a, 'b, T: Borrow<'a, 'b>>(value: T) -> i64 { return 0; } fn main() -> i64 { return 0; }", expected: "S055" },
        Case { name: "unknown trait bound lifetime", source: "module m; trait Borrow<'a> { fn borrow(self: &'a Self) -> &'a i64; } fn call<T: Borrow<'z>>(value: T) -> i64 { return 0; } fn main() -> i64 { return 0; }", expected: "S054" },
        Case { name: "higher-ranked trait bound", source: "module m; trait Borrow { fn borrow(self: &Self) -> &i64; } struct S { value: i64; } impl Borrow for S { fn borrow(self: &S) -> &i64 { return &self.value; } } fn call<T: for<'a> Borrow>(value: T) -> i64 { let reference = value.borrow(); return *reference; } fn main() -> i64 { return 0; }", expected: "" },
        Case { name: "higher-ranked trait bound missing impl", source: "module m; trait Borrow { fn borrow(self: &Self) -> &i64; } struct S { value: i64; } fn call<T: for<'a> Borrow>(value: T) -> i64 { let reference = value.borrow(); return *reference; } fn main() -> i64 { let s = S { value: 1 }; return call(s); }", expected: "T110" },
        Case { name: "higher-ranked function type", source: "module m; fn identity<'a>(value: &'a i64) -> &'a i64 { return value; } fn apply(callback: for<'a> fn(&'a i64) -> &'a i64, value: &i64) -> &i64 { return callback(value); } fn main() -> i64 { let x: i64 = 1; return *apply(identity, &x); }", expected: "" },
        Case { name: "higher-ranked binder mismatch", source: "module m; fn stale<'a, 'b>(value: &'a i64) -> &'a i64 { return value; } fn take(callback: for<'a> fn(&'a i64) -> &'a i64) -> i64 { return 0; } fn main() -> i64 { take(stale); return 0; }", expected: "T001" },
        Case { name: "duplicate higher-ranked binder", source: "module m; fn f(callback: for<'a, 'a> fn(&'a i64) -> &'a i64) -> i64 { return 0; } fn main() -> i64 { return 0; }", expected: "S053" },
        Case { name: "higher-ranked non-function type", source: "module m; fn f(value: for<'a> i64) -> i64 { return value; } fn main() -> i64 { return 0; }", expected: "P025" },
        Case { name: "struct type parameter lifetime violation", source: "module m; struct Holder<'a, T: 'a> { value: &'a T; } fn negative<'a, 'b>(x: &'a i64, y: &'b i64) -> i64 { let holder: Holder<'a, &'b i64> = Holder { value: &y }; return **holder.value + *x; } fn main() -> i64 { return 0; }", expected: "B015" },
        Case { name: "owned type satisfies static bound", source: "module m; fn keep_static<'a, T: 'static>(value: &'a T) -> &'a T { return value; } fn main() -> i64 { let x: i64 = 1; print(*keep_static(&x)); return 0; }", expected: "" },
        Case { name: "static type parameter bound violation", source: "module m; fn keep_static<'a, T: 'static>(value: &'a T) -> &'a T { return value; } fn use_it<'a>(x: &'a i64) -> i64 { let ry: &'a &i64 = &x; let kept = keep_static(ry); return **kept; } fn main() -> i64 { return 0; }", expected: "B015" },
        Case { name: "type parameter lifetime bound violation", source: "module m; fn keep<'a, T: 'a>(value: &'a T) -> &'a T { return value; } fn negative<'a, 'b>(x: &'a i64, y: &'b i64) -> i64 { let ry: &'a &'b i64 = &y; let kept = keep(ry); return **kept + *x; } fn main() -> i64 { return 0; }", expected: "B015" },
        Case { name: "where lifetime bound return", source: "module m; fn good<'a, 'b>(value: &'b i64) -> &'a i64 where 'b: 'a { return value; } fn main() -> i64 { return 0; }", expected: "" },
        Case { name: "tail return lifetime mismatch", source: "module m; fn bad<'a, 'b>(left: &'a i64, right: &'b i64) -> &'a i64 { right } fn main() -> i64 { return 0; }", expected: "B014" },
        Case { name: "return lifetime from value param", source: "module m; fn bad<'a>(value: i64) -> &'a i64 { return &value; } fn main() -> i64 { return 0; }", expected: "B014" },
        Case { name: "explicit lifetime return", source: "module m; fn good<'a>(value: &'a i64) -> &'a i64 { return value; } fn main() -> i64 { return 0; }", expected: "" },
        Case { name: "static lifetime outlives", source: "module m; fn good<'a>(value: &'static i64) -> &'a i64 { return value; } fn main() -> i64 { return 0; }", expected: "" },
        Case { name: "borrow outlives local", source: "module m; fn main() -> i64 { let mut r: &i64; { let x: i64 = 1; r = &x; } print(*r); return 0; }", expected: "B013" },
        Case { name: "move while dyn borrow live", source: "module m; trait Get { fn get(self: &Self) -> i64; } struct S { value: i64; } impl Get for S { fn get(self: &S) -> i64 { return self.value; } } fn main() -> i64 { let s = S { value: 1 }; let d = cast<dyn Get>(&s); let moved = s; print(d.get()); print(moved.value); return 0; }", expected: "B003" },
        Case { name: "nll borrow ends before write", source: "module m; fn main() -> i64 { let mut x: i64 = 1; let r = &x; print(*r); x = 2; print(x); return 0; }", expected: "" },
        Case { name: "nll reborrow ends", source: "module m; fn main() -> i64 { let mut x: i64 = 1; let r = &mut x; let s = &mut *r; *s = 2; print(*s); *r = 3; print(*r); return 0; }", expected: "" },
        Case { name: "await in for body and async contract", source: "module m; async fn gate(v: bool) -> bool effect pure { await yield_now(); return v; } async fn f(n: i64) -> i64 effect pure contract { requires await gate(n > 0); ensures old(await gate(true)) == true; } { for i in 0i64..2i64 { await gate(true); } return n; } async fn main() -> i64 { return await f(1); }", expected: "" },
        Case { name: "duplicate impl", source: "module m; trait T { fn f(a: &Self) -> void; } struct S { x: i64; } impl T for S { fn f(a: &S) -> void {} } impl T for S { fn f(a: &S) -> void {} } fn main() -> i64 { return 0; }", expected: "S038" },
        Case { name: "missing trait method", source: "module m; trait T { fn required(a: &Self) -> void; } struct S { x: i64; } impl T for S {} fn main() -> i64 { return 0; }", expected: "S016" },
        Case { name: "missing associated type", source: "module m; trait T { type Item; fn get(a: &Self) -> Self.Item; } struct S { x: i64; } impl T for S { fn get(a: &S) -> i64 { return a.x; } } fn main() -> i64 { return 0; }", expected: "S043" },
        Case { name: "unknown associated type", source: "module m; trait T { type Item; } struct S { x: i64; } impl T for S { type Other = i64; } fn main() -> i64 { return 0; }", expected: "S044" },
        Case { name: "orphan impl", source: "module m; import std.string; trait T { fn f(a: &Self) -> void; } impl T for string { fn f(a: &string) -> void {} } fn main() -> i64 { return 0; }", expected: "" },
        Case { name: "async reference", source: "module m; async fn f(x: &i64) -> i64 effect pure { return *x; } fn main() -> i64 { return 0; }", expected: "S037" },
        Case { name: "or pattern binding", source: "module m; enum E { A(i64), B(i64) } fn main() -> i64 { let e = E.A(1); match e { E.A(x) | E.B(x) => { print(x); }, } return 0; }", expected: "T122" },
        Case { name: "unknown supertrait", source: "module m; trait Child: Missing { fn child(a: &Self) -> i64; } fn main() -> i64 { return 0; }", expected: "S045" },
        Case { name: "supertrait cycle", source: "module m; trait A: B { fn a(self: &Self) -> i64; } trait B: A { fn b(self: &Self) -> i64; } fn main() -> i64 { return 0; }", expected: "S046" },
        Case { name: "missing supertrait impl", source: "module m; trait Base { fn base(self: &Self) -> i64; } trait Child: Base { fn child(self: &Self) -> i64; } struct S { x: i64; } impl Child for S { fn child(self: &S) -> i64 { return self.x; } } fn main() -> i64 { return 0; }", expected: "S049" },
        Case { name: "associated type bound", source: "module m; trait Label { fn label(self: &Self) -> i64; } trait Source { type Item: Label; fn get(self: &Self) -> Self.Item; } struct Bad { x: i64; } struct Holder { item: Bad; } impl Source for Holder { type Item = Bad; fn get(self: &Holder) -> Bad { return self.item; } } fn main() -> i64 { return 0; }", expected: "S047" },
        Case { name: "dyn associated return", source: "module m; trait Source { type Item; fn get(self: &Self) -> Self.Item; } struct S { x: i64; } impl Source for S { type Item = i64; fn get(self: &S) -> i64 { return self.x; } } fn main() -> i64 { let s = S { x: 1 }; let d = cast<dyn Source>(&s); print(d.get()); return 0; }", expected: "T093" },
    ];
    let options = CompileOptions::default();
    let mut failures = Vec::new();
    for case in cases {
        let result = compile_source("test.saq", case.source, &options);
        if case.expected.is_empty() {
            if result.has_errors() {
                failures.push(format!(
                    "{} unexpectedly failed: {:?}",
                    case.name, result.diagnostics
                ));
            }
            continue;
        }
        let codes = result
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.code.as_str())
            .collect::<Vec<_>>();
        if !result.has_errors() {
            failures.push(format!("{}: expected error {}", case.name, case.expected));
        } else if !codes.iter().any(|code| code.starts_with(case.expected)) {
            failures.push(format!(
                "{}: expected {}, got {:?}: {}",
                case.name,
                case.expected,
                codes,
                result
                    .diagnostics
                    .iter()
                    .map(|diagnostic| diagnostic.message.clone())
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
