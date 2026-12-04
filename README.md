# Saq

Saq 是一个面向 AI Agent 时代的静态编译系统编程语言、编译器、LLVM 后端和全局增量构建系统。本仓库依据 [`draft/language_specs.md`](draft/language_specs.md) 与 [`draft/building_system.md`](draft/building_system.md) 从零实现。

**状态：v0.1 可用的端到端实现。** 当前实现可以编译真实的 Saq 程序为原生可执行文件，并通过增量模块缓存、全局构建服务器、引用图、Pin/Trash/Cost-aware GC 在多个 Agent/项目之间共享产物。

```bash
cargo build --workspace
./target/debug/saq run examples/hello.saq
./target/debug/saq test .
./target/debug/saq build examples/project
./target/debug/saq server --bind 127.0.0.1:7878 --root ~/.saq/global
```

## 1. 已实现的语言

| 领域 | 实现 |
|---|---|
| 模块 | `module a.b;`、显式 `import`、`as` 别名、跨模块类型/函数/trait/常量、循环导入检测 |
| 类型 | `bool`、`i8..i64`、`u8..u64`、`usize`、`f32/f64`、`char`、`string`、`void`、数组、切片、引用、原始指针、函数类型、泛型、`dyn Trait`、`Rc<T>`、`Gc<T>` |
| 数据结构 | struct、tagged-union enum（unit/tuple/struct payload）、const、type alias、struct invariant |
| 函数 | 普通/导出/async/unsafe 函数、泛型函数、trait 方法、无捕获/有捕获 Lambda、显式捕获、按值/按引用捕获 |
| 控制流 | `if/else` 表达式、`while`、`for`（range/array/slice/string）、`loop`、`break`、`continue`、`return`、穷尽 `match`、guard、or-pattern、struct-variant pattern |
| 抽象 | 静态 trait 分发、`dyn Trait` vtable 分发、supertrait/arbitrary-subset trait-object upcasting、coherent specialization（structural subsumption/overlap diagnostics）、negative overlap reasoning、trait bounds、supertrait 继承、associated types/associated-type bounds/generic associated types (GAT, type/lifetime/const constructors)、default methods、模块内泛型单态化 + 跨模块 dictionary/type-erasure、const generics、function/trait-level higher-kinded type constructors (`F<_>` / `F<T>`) |
| 安全 | CFG-based NLL region solver、显式 lifetime 参数/标注、`'a: 'b` bounds、struct/type-path lifetime args、`for<'a>` higher-ranked function types/trait bounds、lifetime-parameterized trait paths、`dyn Trait<'a>`、跨模块 lifetime contract metadata、`Rc<T>` 引用计数、`Gc<T>` moving/compacting tracing GC（handle indirection、async frame/aggregate/erased-generic root maps、parallel/concurrent collect、mutator stress）、跨模块 drop specialization、reborrow、不相交 field/index place、借用冲突、不可变赋值、引用逃逸检查、`unsafe` 强制、边界/除零运行时检查 |
| Effect | `effect pure`、`effect [io, network, ...]`、私有函数 effect 推导、调用链传播、公共接口显式要求、effect policy deny/allow |
| Contract | `requires`、`ensures`、`result`、`old(...)`、runtime/静态/关闭模式、静态 call-site precondition（含线性不等式投影与区间乘积）、return postcondition、loop-exit invariant、heap-cell `*ref`/`old(*ref)` 验证（含多引用 swap）、struct invariant 构造与字段赋值检查 |
| FFI | `extern "C" { fn ... }`、原始 C ABI 调用、FFI/unsafe effect |
| Async | `async fn` + `await`、heap-frame poll 状态机 lowering、Opaque Task handle、跨模块 async、async main、Task 取消 |
| 标准库 | `std.io`、`std.math`、`std.option`、`std.result`、`std.string` |

语言参考见 [`docs/01-language.md`](docs/01-language.md)。与 draft 的逐条映射见 [`docs/00-overview.md`](docs/00-overview.md)。

## 2. 编译器架构

```text
.saq source
   │  Lexer (saq-lexer)
   ▼
  AST (saq-ast)
   │  Recursive-descent parser (saq-parser)
   ▼
Program / module scopes (saq-semantic::program)
   │  Name resolution, type checking, generics, traits, effects
   ▼
HIR (saq-semantic::hir)
   │  Effect inference/policy, ownership/borrow checking, contracts
   ▼
Monomorphic LLVM IR (saq-codegen)
   │  textual LLVM IR + clang
   ▼
native object(s) ── link with C runtime (print/panic/alloc/async task)
   ▼
executable
```

关键实现选择：

- **LLVM 后端输出 textual LLVM IR，再由 clang 汇编/链接。** 这样不绑定某个 LLVM shared library 版本，同时仍使用 LLVM 的优化、寄存器分配、目标文件和链接器。每个模块生成的 LLVM IR 可以独立编译成 `.o`。
- **Hybrid 泛型 ABI。** 模块内调用继续按具体类型/const 参数单态化；跨模块且落在安全子集内的泛型函数使用稳定 `saq_erased_<hash>(dict, ret, args...)` 入口，dictionary 携带 `size/align` 和 trait 方法指针，公共 ABI 不暴露实例布局。其他情况回退到 `linkonce_odr` 单态化。
- **静态 + 动态 trait。** 静态调用直接解析到 impl；`dyn Trait` 使用 `{ data_ptr, vtable_ptr }`，vtable 是稳定顺序的 `[N x ptr]`。trait default methods 会在每个 impl 中物化为具体函数，占用正常 vtable slot；supertrait 的 vtable slot 按深度优先展开，静态/泛型调用可透传 supertrait 方法；associated types 通过 `Self.Item` + impl 映射在静态调用和 default method 中替换，associated-type bounds 参与 projection 方法解析；generic associated types（`type Item<T>` / `T.Item<U>`）通过 impl 模板和 `associated_type_params` interface metadata 支持。
- **Async 使用 Opaque Task Handle + LLVM poll 状态机。** 每个 `async fn` lower 为 heap frame + `poll(task)`：entry 根据 state dispatch 到 resume label，await 在 child pending 时保存状态并返回 `PENDING`，`Task` 运行时以 `block_on` 驱动 waiting 链。公共 ABI 只暴露 `ptr` Task handle，不暴露 frame/state 布局。
- **Closure 环境。** 闭包值是 `{ fn_ptr, env_ptr }`；显式捕获的变量复制或按引用存入 env，闭包函数通过隐藏 env 参数恢复捕获。
- **诊断带稳定 code。** `P***` 解析、`S***` 名称/签名、`T***` 类型/effect/contract、`B***` 所有权、`E***` effect 策略。`saq check` 返回文件/行列和源码片段。

## 3. 构建系统

`saq.toml`：

```toml
[package]
name = "demo"
version = "0.1.0"
entry = "src/main.saq"

[build]
optimization = "O3"
contracts = "runtime"
# allowed_effects = ["io", "alloc"]
# denied_effects = ["process"]

[registry]
url = "https://127.0.0.1:7878"
mirrors = ["https://mirror.example:7878"]
ca_cert = "ca.pem"
token_file = ".registry-token"
public_key = "..."          # 可选；配置后强制校验 Ed25519 bundle 签名

[dependencies]
mathlib = { version = "^1.2" }                 # registry + semver
local = { path = "../local", version = "0.1.0" }
```

构建特性：

- 扫描项目与 path 依赖的 `src`，从 entry module 沿 import 图做拓扑排序；
- 每个 module 独立生成 LLVM IR、编译 object，最终链接；
- `ActionKey = hash(compiler version, module source hash, interface hash, transitive dependency source hash, optimization, target, contract mode, effect policy)`；每个模块使用其所属 package 的 `[build] optimization`，因此同一项目中 dependency 可以用 O0 而 root 用 O3，artifact/action key 独立缓存；
- 本地全局 cache 默认在 `~/.saq/cache`（`SAQ_CACHE_DIR` 可覆盖）。每个 action 有 `module.o`、`module.ll`、`metadata.json`，object 同时进入 CAS；
- 文件锁防止多个 Agent/进程重复编译同一 action；同进程/跨进程 double-check cache；
- 只改动 main 时，未变模块 object 直接复用；
- 支持 source-level `effect_policy { allow [...] ; deny [...] ; }`，按 module 静态检查 effects（allow 违例 `E007`、deny 违例 `E006`、未知 effect `S033`），并与 manifest 的 `allowed_effects`/`denied_effects` 独立叠加；
- 支持受限的自定义 `Drop` 接口：`trait Drop { fn drop(self: &mut Self) -> void; }` + concrete struct impl，custom drop 在字段析构前执行，locals 按声明逆序析构；generic/enum Drop impl 和错误签名分别报告 `S061`/`S060`；`Drop::drop` 的 effects 会传播到包含该类型值的函数（缺失时 `E008`）；
- static contract verifier 支持 bounded `forall` / `exists`（N 必须为编译期常量，展开上限 64），可跨模块证明 scalar、`*ref` heap cell、数组元素、struct 字段和 nested 量化谓词；非静态边界报 T141，false 后置条件报 T125；
- 支持 `std.fs.FileSystem` capability：`std.fs.open(root)` 创建受限 capability，`read_file/write_file/is_allowed` 强制路径在 root 下，`../` 和 root 外绝对路径被拒绝；api 必须传入 `&FileSystem`，配合 source-level effect policy；
- 支持 `std.sandbox.run(profile, task)`：在 fork 出的子进程中应用 macOS Seatbelt profile 后执行 Saq 任务，可限制文件写入/网络等 OS 资源，exit code 回传；
- manifest 支持 `[security] untrusted = ["dep"]` 与 `profile = "sandbox.sb"`：当存在 untrusted 依赖时，profile 会嵌入可执行文件的 entry wrapper，并在 `main` 之前调用 `sandbox_init`，因此直接运行构建产物也会被 OS sandbox；未提供 profile 时生成限制网络和 root 外写入的默认 profile；`saq run --sandbox <profile>` 仍可在外部再包一层 sandbox-exec；未知依赖报 `B133`；
- stdlib 提供 atomic（`std.atomic.new/load/store/add/swap/compare_exchange`）、process（`std.process.id/run/exit`）、shared memory（`std.shared.create/open/read/write/close/unlink`）和 network API：阻塞 TCP/UDP、nonblocking `set_nonblocking/wait_readable/wait_writable/try_send/try_recv/connect_timeout`，以及基于 Network.framework 的 TLS `tls_server/tls_accept/tls_connect/tls_connect_insecure/tls_send/tls_recv/tls_close`（PKCS#12 证书、系统信任链校验、握手超时；close 会取消 session/listener 并在回调队列上释放 Network.framework 对象）；使用 C11 atomics / POSIX shm / getaddrinfo+socket，effects 为 `[sync]`/`[process]`/`[network]`；
- stdlib 提供文件 I/O（`std.io.read_file/write_file/file_exists`）、OS thread（`std.thread.spawn/join`）、channel（`std.sync.channel/send/recv`）和 mutex（`std.sync.mutex/lock/unlock`），使用 macOS/POSIX runtime，effects 为 `[io]`/`[thread]`/`[sync]`；
- 模块 interface 写入 `.saq/interfaces/<module>.json`，包含稳定 symbol、类型、effects、contract 标记、drop specialization 元数据和 ABI version；
- 支持显式 `@abi(resilient)` 的 ownership-aware getter/setter ABI：跨模块字段读取/赋值通过 `saq_resilient_get_*` / `saq_resilient_set_*`，支持 scalar、Copy 非标量、non-Copy 字段（如 `string`）以及嵌套 resilient struct 字段；getter 对 non-Copy 字段执行 move 并清零源字段，setter 先 drop 旧值再写入；嵌套访问通过 `saq_resilient_ref_*` 获取字段地址，支持 `outer.inner.value` 读写；source-less binary module 可直接消费；未显式标注或未知字段类型以 B131 拒绝；
- 支持 source-less binary package：dependency 可提供 `.saq/bin/manifest.json` + interface JSON + object；consumer 从 interface 生成 declaration-only stub，校验 ABI version/target 后直接链接 object，不读取 library 源码；支持 non-generic functions、ERASED generic functions、exported-monomorphization generic functions、`@template` consumer-driven generic functions（interface 携带自包含源码模板）、generic/non-generic trait declarations（含 associated types、associated-type constructors 和 supertraits）、generic frozen struct、generic resilient struct（按导出实例生成 accessor）、generic/non-generic enum 和带序列化值的 exported const；struct 需显式 `@abi(frozen)` 或 `@abi(resilient)`；
- `--server URL` 时先查全局构建服务器 artifact，miss 后本地编译并上报 object 与依赖引用；
- 默认 cache 路径是全局的，多个仓库共享同一个 action namespace；
- registry 依赖按 semver 选择最高兼容版本，解析结果写入 `saq.lock`，包含版本、BLAKE3 checksum、签名和依赖闭包；后续构建优先复用 lockfile 与 bundle cache；
- registry 支持 HTTPS、bearer token、CA 校验、`/v1/discovery` mirror 自动发现和 health/cooldown failover；`saq publish` 可从包目录生成 bundle、用 Ed25519 PKCS#8 key 签名并发布；
- registry bundle 是确定性 JSON `{name, version, files}`，可选 Ed25519 detached signature；
- `saq vendor` 将解析后的 registry package 复制到 `vendor/<name>-<version>`；离线构建优先使用 vendor，并继续复用 lockfile；
- 传递依赖、cache 复用、版本无解、错误签名和离线 vendor 都有集成测试。

详见 [`docs/04-build-system.md`](docs/04-build-system.md)。

## 4. 全局构建管理器

`saqd`（`saq server`）提供：

- 客户端注册、心跳、租约过期、三种 mode（native/local_docker/remote）；
- dependency/checksum 引用图；
- artifact Put/Lookup/Get、依赖声明、Pin/Unpin；
- source package registry：publish、semver version index、bundle download；
- Trash、restore、禁用 trash 时直接删除；
- 成本感知 GC：引用/可达性、Pin、cache limit、reuse hits、fetch cost、rarity/age 评分；
- per-key compile action claim/complete，保证多个 Agent 只编译一次；
- remote worker 注册/心跳、action queue、claim/execute/complete/fail 循环、worker lease 过期 requeue；
- HTTPS（PEM cert/key）、bearer-token API auth、worker capability + capacity/resource-cost 调度；
- 可操作 dashboard、Prometheus `/metrics`、结构化 `/v1/logs`；
- 配置 API（cache size、log size、pin/trash、lease、默认 optimization、最大并发）。

启动：

```bash
./target/debug/saq server --bind 127.0.0.1:7878 --root ~/.saq/global
# 浏览器打开 http://127.0.0.1:7878/
```

远端缓存构建：

```bash
./target/debug/saq build examples/project --server http://127.0.0.1:7878
```

远程 worker 执行：

```bash
./target/debug/saq worker --server https://127.0.0.1:7878 --id worker-1 --token secret --ca-cert ca.pem
./target/debug/saq build examples/project --server https://127.0.0.1:7878 \
  --remote --token secret --ca-cert ca.pem
```

`--remote` 在本地 cache miss 后提交完整 module action（所有 source unit + 编译选项 + action key），server 排队并由 worker claim；worker 编译 object、上传 artifact、complete action，server 更新 client 引用图。worker 失联超过 lease 后 action 自动 requeue。

详见 [`docs/05-global-manager.md`](docs/05-global-manager.md)。

## 5. CLI

```text
saq check <file|project>        类型/effect/ownership 检查
saq build <file|project>        编译为原生可执行文件
saq run <file|project>          编译并运行
saq test [path]                 运行 tests/ 下的端到端程序
saq publish <package> --registry URL --key key.der
saq vendor <project>            复制 registry 依赖到 vendor/
saq abi <file|project>          输出稳定 module interface JSON
saq hir <file>                  输出 checked HIR（调试）
saq worker --server URL         claim/execute remote compile actions
saq server                      启动全局构建服务器
```

`saq test` 的测试文件可以写：

```saq
// expect: 42
// exit: 0
module test.example;
fn main() -> i64 { print(42); print("\n"); return 0; }
```

## 6. 测试与稳定性证据

当前测试覆盖：

- lexer/parser 单元测试与 2000+ 随机输入 fuzz（无 panic，始终产生 EOF）；
- parser 恢复测试、关键字/属性/泛型/pattern/type 语法；
- 64 个端到端 conformance/测试程序（结构体、enum、match、泛型、trait/default method/associated type/supertrait、dyn、explicit lifetime bounds/type-param bounds/struct field lifetime substitution/higher-ranked function/trait bounds, lifetime-parameterized trait paths, dyn trait-object lifetime args, specialization and upcasting、NLL/reborrow/disjoint place、contract、async state machine/yield/cancel/control flow/nested await、async frame/result drop、parallel GC/mutator stress、closure、自动 drop glue/leak check、type alias、const generic、slice、unsafe、FFI、stdlib、invariant、失败路径）；
- 99 个稳定错误诊断用例（类型、effect、borrow、move、边界、泛型推断、trait/associated type 等）；
- 20 模块链、120 函数/40 struct 大型程序、80 层嵌套表达式、多泛型实例的 stress；
- 构建系统：增量 cache hit、接口变更失效、force rebuild、path dependency、跨模块 drop specialization/generic drop dictionary、registry semver 解析/lockfile/Ed25519 签名/vendor/HTTPS/auth/mirror + region discovery/health failover/multi-region trusted key ring/key_id 分发、shared-ABI cross-version cache/remote reuse、4 线程并发构建、server-backed remote cache、remote worker 执行循环、HTTPS/bearer auth、capability/capacity 调度、denied effect policy；
- 跨模块泛型 dictionary ABI：opaque `identity<T>`、`apply<T: Scale>` 经 `erased_symbol`/dictionary 调用，合同泛型回退单态化，并检查 module IR/interface JSON；
- 全局 server：注册、artifact、依赖引用、删除客户端→trash→restore、pin/unpin、cache limit GC、16 并发 action claim 去重、lease、dashboard/metrics/config。

运行：

```bash
./scripts/check.sh
```

或单独：

```bash
cargo test --workspace -- --test-threads=1   # 276 passed, 1 ignored
./target/debug/saq test .                    # 64 passed
```

## 7. 目录

```text
crates/saq-common       Span、诊断、hash、target、编译选项
crates/saq-lexer        Lexer + token
crates/saq-ast          AST
crates/saq-parser       递归下降 parser + 错误恢复
crates/saq-semantic     名称解析、类型、泛型、trait、effect、contract、borrow、HIR、interface
crates/saq-codegen      HIR -> textual LLVM IR、vtable、async、closure、runtime
crates/saq-driver       parse -> analyze -> codegen -> link
crates/saq-build        manifest、module graph、action cache、CAS、server client、test runner
crates/saq-server       全局构建管理器 HTTP server + dashboard
crates/saq-cli          saq 命令行
libs/std                Saq 标准库源码
tests/cases             端到端 conformance 程序
examples/               示例与多模块项目
docs/                   设计、语言、ABI、构建系统、测试文档
draft/                  原始设计稿
```

## 8. 设计边界与后续

本 v0.1 明确保留的边界：

- `await` 支持嵌套在二元表达式、函数调用参数、struct/enum/array 字面量、`if`/`match`/循环条件与短路表达式中；codegen 前会做 ANF lowering，把跨 await 的临时值放入 async frame。
- `for` range/array/slice/string 循环的 index/end/pointer/len 状态进入 async frame，因此 header/body 都可以 await；async `requires`/`ensures` 和 `old(...)` snapshot 也支持 await。
- package 依赖支持 path 与 HTTP/HTTPS registry；registry 使用 semver、BLAKE3 checksum、Ed25519 签名、bearer auth、`/v1/discovery` mirror/region 自动发现、health/cooldown failover、`saq.lock` 和 `saq vendor`。多区域 key distribution 通过 manifest `trusted_keys`、discovery `/v1/keys`、`key_id` 选择与 region URL 合并实现；签名 key manifest 支持 generation/rotation/revocation、pinned `root_keys` 校验、rollback/equivocation 拒绝与 region key 透明发布，未 pin/已撤销的区域 key 会被拒绝。`saq server` 可直接作为 hosted registry/global cache；公共托管部署、根 key 仪式和跨 registry transparency-log gossip 仍需运维。
- 没有 tuples、class、继承、operator overloading、隐式转换、隐式 import（符合 draft exclusion）。
- 函数/struct/type path 支持显式 lifetime 参数与 `&'a T` / `&'a mut T` 标注；`'a: 'b` bounds（含 where 子句）参与返回 lifetime 检查，类型参数 `T: 'a` 在泛型函数调用和 named-type 实例化处校验，named-type lifetime args 会替换进 struct field 类型，`for<'a> fn(...) -> ...` higher-ranked function types 会进入 HIR/ABI 并参与 NLL 返回值传播，`T: for<'a> Trait<'a>` 形式的 higher-ranked trait bound 及 lifetime-parameterized trait path 会保留并参与 impl/bound 检查。`dyn Trait<'a>` 的 lifetime 参数、vtable 选择和动态方法 lifetime 替换已实现；supertrait trait-object upcasting 和 concrete-over-blanket impl specialization 已实现。structural subsumption 驱动的 specialization coherence、重叠/等价 impl 诊断和 deterministic impl selection 已实现；非连续/重排 trait-set upcast 通过 vtable remap adapter 已实现；模块 interface 记录 lifetime params、参数/返回 lifetime 集（含 elided `_`）、return-source 关系、`param_has_reference`、`higher_ranked_params` binder 数和 const/constructor 元数据；lifetime 收集会带类型/lifetime 替换地递归遍历嵌套 struct/enum 字段，使聚合返回值中隐藏的 elided 引用也进入摘要；trait interface 为每个方法记录 `method_lifetimes`，静态和 `dyn` 跨模块方法调用同样执行 `B126` 校验，trait lifetime 参数按 `Self` 携带的外部输入处理；单返回 lifetime 的函数会用 NLL body-inferred return-source 覆盖类型推导结果，使 elided/统一 lifetime 接口也能精确记录实际别名参数；return-source 分析在 `if`/`match` 汇合点合并环境，并对 `while`/`for`/`loop` 迭代到不动点，因此仅在某个分支或可能零次执行的循环体中赋值的别名会记录 entry 与 body 两边的来源；alias 环境按 struct field/index 建树，struct literal、字段读取和字段赋值保留逐字段来源，`if true` / `if 1 < 2` 等可静态判定的条件只分析实际分支；未知 `if` 条件会规范化为 predicate tree（bool 参数、整数比较、`not`/`and`/`or`），对 representative 参数值重跑 body summary 后发布 `conditional_return_from_params`；调用点用字面量/常量参数求值并选择分支来源；非恒定实参则使用外层 `if`/`else` 的符号化路径事实（bool 局部变量、整数比较及 else 的否定事实）选择分支，helper 的 `return_predicate` 会多级传播到调用者；trait interface 发布 `method_predicates`，static/dynamic/generic `T: Check` 调用都能传播条件事实；associated-type 参数/返回投影（`Self.Input`、`Self.Output = bool`）也保留 predicate summary；泛型函数返回 `T.Output` 时，仅当所有 impl 都解析为 `bool` 才发布 predicate；`while` body 使用条件 true 事实；value-dependent solver 对数值/bool 状态迭代到有界 fixed point（如 `i = i + 1` 到 `i == 3`），并跟踪 local 间 relational facts（如 unbounded `while i < bound` 退出后的 `i >= bound`；入口 guard `i <= bound` + 循环增量可证明退出后 `i == bound`；运行时 `step` 经 `step >= 1 && step <= 1` guard 收窄后可证明 `i = i + step` 循环的 `i == bound`，而仅 `step >= 1` 时保持保守；loop state 还保存 multi-local difference bounds（如 `i - j <= 5`），两个 local 同步更新时保持 offset，并对三个及以上 local 做 transitive difference closure（如 `i <= j && j <= k` 可证明 `i <= k`）；四 local + symbolic offset（如 `offset = 5`、`i - j <= offset`、`j - k <= offset`、`k - l <= offset`）可经闭包证明 `i - l <= 15`；runtime `offset <= 5` 与五条链式 difference 可证明五 local 的 `i - m <= 20`；six-local 测试还支持 `i - j <= k - l` 形式的 difference-of-differences，并与五条 pairwise edge 的闭包同时保持；general affine 域支持 `coeff * i - 3 * j + k <= 4`（coeff 是已知 local）等三项以上线性不变量；符号 step 循环还会保留已证明的常量上下界，如从 `i = 10` 与 `step >= 1` 的 `i = i + step` 退出后仍可证明 `i >= 10`，但不会错误声称 `i >= 11`），exit 将条件 false、body-exit invariant 与所有 `break` 快照取交集，支持 break/continue 循环后的条件推断。
- trait 支持 default methods、associated types、associated-type bounds、supertrait 继承、generic bound 上的 `T.Item` projection、concrete-over-blanket specialization，以及 contiguous/non-contiguous supertrait trait-object upcasting（runtime vtable remap）；generic associated types（type/lifetime/const-parameterized projections、impl template substitution、interface metadata）、structural specialization coherence、negative overlap reasoning 和 deterministic maximal-impl selection 已实现；函数级与静态 trait/impl 位置的 higher-kinded type constructor 参数（`F<_>`、`F<T>`、`call<Box, T>`、`impl Mapper<Box>`）、associated type constructor（`type Apply<F<_>, G<_>>` / `T.Apply<Box, Box>` / 嵌套 `F<G<i64>>` / higher-rank `T.Apply<F, G>` / partial `Pair<i64>` / `F<i64>`，kind 从 base bound 与完整 supertrait closure 解析）、const GAT（`type Array<const N: usize>` / `T.Array<3>`）和 kind/arity 检查已实现；dyn HKT trait-object projection（`dyn Mapper<Box>`）已支持；更复杂的 projection 仍有限。
- remote worker 执行循环、HTTPS、bearer-token auth、capability/capacity 调度已实现；worker 会在本机运行 clang 编译提交的源码，仍需部署在受控网络并为 worker 配置 OS 级 sandbox。`[build] shared_abi = true` 时，cache/remote key 使用稳定 `ABI_VERSION` 而不是 compiler version，worker 可执行旧版本提交的 ABI-compatible action；非共享模式仍严格拒绝版本不一致。高级配额、跨区域调度和 TLS mirror 运维仍是后续工作。
- LLVM 后端支持 target-aware ABI IR：`x86_64-pc-windows-msvc` 输出 COFF data layout、`win64cc` extern 声明与调用、runtime 声明、raw COFF symbol、`dso_local win64cc main`、`uwtable` 和 Windows module flags；`saq build --emit-ir --target x86_64-pc-windows-msvc` 可直接生成 IR，测试会再用 `clang -target ... -c` 验证 COFF object。runtime 已提供 `_WIN32` 端口（SRWLOCK/CONDITION_VARIABLE、`_beginthreadex`、`GetSystemInfo`、`SwitchToThread`/`Sleep`、CRT process exit/abort），`scripts/windows-cross-check.sh` 可用 Zig windows-gnu CRT 链接出 PE32+；原生 Windows 执行/MSVC CRT 运行由 `.github/workflows/windows-native.yml` + `scripts/windows-native-smoke.ps1` 在 `windows-latest` 上执行 `saq test .`、runtime smoke 和 hello.exe，并上传 `windows-native-evidence` artifact；原生 Windows x86-64 CI 已通过（run 47028609413）：Rust tests、`saq test .` 62/62、runtime smoke 和 hello.exe；证据见 `evidence/windows-native/`。
- 工具链提供 `check` / `fmt` / `lsp` / `doc` / `abi` / `hir` / `test` / `build` / `server`；`saq fmt` 是 token-based、保留 doc comment 的幂等 formatter，支持 `--indent-width`、`--tabs`、`--line-ending lf|crlf`、`--max-width` 行宽换行和 `--no-final-newline`；`saq lsp` 提供 full-document sync、诊断（含跨模块）、关键字/标识符补全、local/跨模块 go-to-definition、hover、rename、workspace symbols、document symbols 和 `textDocument/formatting` workspace edit；`saq doc` 按模块从 doc comment 和签名生成 Markdown。
- `string`、closure env、Task handle、`Rc<T>`、`Gc<T>` 和 struct/enum/array 聚合值支持 drop/root handling；`Rc<T>` 使用引用计数，`Gc<T>` 使用稳定 handle indirection + semispace moving/compacting collector。同步函数与 async frame 中的直接/聚合 `Gc<T>` 字段由编译器生成精确 root maps；task destroy 会注销 frame roots。`gc_collect()` 先并发并行 marking，再短暂 stop-the-world 重扫/压缩；`gc_collect_concurrent()` 从独立 collector thread 调用同一路径，`gc_stress()` 在多个 OS 线程中同时分配/更新 roots 并触发 collection。跨模块 erased generic call 通过 dictionary 的 `roots_arg`/`root_count_arg` 传递具体类型的 GC root offsets，caller 和 callee 都会注册对应参数 frame，因此 `Gc<T>` 和含 `Gc` 字段的聚合类型在 generic 调用期间不会被误回收。drop glue 对每个具体类型生成 module-qualified `saq_drop_<hash>` specialization（lifetime-erased、`linkonce_odr`），generic 跨模块调用通过 dictionary 的 `drop_arg:<index>` 分派；`alloc/free` 仍是显式 raw 内存 API。

详细路线见 [`docs/07-roadmap.md`](docs/07-roadmap.md)。

## 9. License

MIT OR Apache-2.0。
