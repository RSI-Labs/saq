# Saq Language Specification v0.1

**Language Category:** General-Purpose Compiled Systems Programming Language  
**Design Target:** AI-Agent-Native Programming  
**Compilation Target:** Native Machine Code / LLVM  
**Type System:** Strong Static Typing  
**Module ABI:** Stable Binary ABI  
**Generic Model:** Hybrid Monomorphization + Type Erasure

---

# 1. Language Design Philosophy

Saq 的核心设计目标：

1. Minimal Syntax：最少的语法规则。
2. Explicit Semantics：显式表达类型、依赖、权限和行为。
3. Static Compilation：静态类型检查和原生编译。
4. Predictable Compilation：编译行为确定、可增量缓存。
5. Agent-Friendly：便于 AI Agent 生成、理解、修改和验证。
6. Stable ABI：公共模块拥有稳定二进制接口。
7. Safe by Default：默认安全，危险操作必须显式声明。
8. Composable：支持通用库、系统编程、并发、网络和数值计算。

设计原则：

- 一种功能尽量只有一种主要语法。
- 禁止不必要的隐式转换和隐式行为。
- 不支持 Class 和继承。
- 不支持 Operator Overloading。
- 不支持复杂宏系统。
- 不依赖全局隐式类型推导。
- 所有公共依赖必须显式声明。

# 2. Lexical Structure

## 2.1 Comments

```rust
// Single-line comment

/*
   Multi-line comment
*/
```

## 2.2 Identifiers

```text
identifier = letter { letter | digit | "_" }
```

建议采用 snake_case。

类型名称采用 PascalCase。

## 2.3 Literals

```rust
100
100u64
-100i64
3.14f64
true
false
"hello"
'a'
```

支持：

- Integer literals
- Floating-point literals
- Boolean literals
- String literals
- Character literals

## 2.4 Semicolons

普通语句、变量声明、结构体字段和 import 声明必须使用分号。

不采用自动分号插入。

# 3. Modules and Imports

每个源文件是独立的编译单元。

```rust
module math;

import std.io;
import std.math;
import package.vector as vector;

export fn add(a: i64, b: i64) -> i64 {
    return a + b;
}
```

规则：

- 一个文件只有一个 module。
- import 必须显式。
- export 必须显式。
- 禁止隐式导入。
- 禁止通配符导入。
- 禁止跨模块隐式符号解析。
- 公共接口必须具有完整类型信息。

# 4. Variables and Constants

## 4.1 Immutable Variables

```rust
let x: i64 = 100;
let name: string = "Saq";
```

## 4.2 Mutable Variables

```rust
let mut counter: i64 = 0;

counter += 1;
```

## 4.3 Type Inference

```rust
let x = 100;
let y = x + 200;
```

允许局部类型推导。

函数参数、公共接口和公共字段必须显式声明类型。

## 4.4 Constants

```rust
const MAX_SIZE: usize = 1024;
```

常量必须在编译期确定。

# 5. Primitive Types

| Type | Description |
|---|---|
| bool | Boolean |
| i8 | Signed 8-bit integer |
| i16 | Signed 16-bit integer |
| i32 | Signed 32-bit integer |
| i64 | Signed 64-bit integer |
| u8 | Unsigned 8-bit integer |
| u16 | Unsigned 16-bit integer |
| u32 | Unsigned 32-bit integer |
| u64 | Unsigned 64-bit integer |
| usize | Native-size integer |
| f32 | 32-bit floating point |
| f64 | 64-bit floating point |
| string | UTF-8 string |
| void | No return value |

不允许隐式类型转换。

类型转换必须显式执行：

```rust
let x: i64 = 100;
let y: f64 = cast<f64>(x);
```

# 6. Compound Types

## 6.1 Struct

```rust
struct User {
    id: u64;
    name: string;
    age: u32;
}
```

初始化：

```rust
let user = User {
    id: 1,
    name: "Alice",
    age: 20,
};
```

修改：

```rust
let mut user = User {
    id: 1,
    name: "Alice",
    age: 20,
};

user.age = 21;
```

规则：

- 不支持 Class。
- 不支持继承。
- 不支持隐式构造函数。
- 不支持隐式字段初始化。
- Struct 是明确的数据布局。
- 方法优先采用普通函数表达。

## 6.2 Enum

```rust
enum Status {
    Idle,
    Running,
    Finished,
    Failed,
}
```

带数据的 Enum：

```rust
enum Result {
    Ok(i64),
    Error(i32),
}
```

Enum 使用 Tagged Union。

## 6.3 Arrays

固定数组：

```rust
let values: [i64; 4] = [1, 2, 3, 4];
```

Slice：

```rust
let values: []i64;
```

## 6.4 Tuples

第一版暂不支持 Tuple。

需要组合多个值时使用 Struct。

# 7. Functions

## 7.1 Function Declaration

```rust
fn add(a: i64, b: i64) -> i64 {
    return a + b;
}
```

无返回值：

```rust
fn print_value(value: i64) -> void {
    print(value);
}
```

## 7.2 Exported Functions

```rust
export fn calculate(x: i64) -> i64 {
    return x * 2;
}
```

公共函数必须声明完整参数和返回类型。

## 7.3 Function Types

```rust
type BinaryOp = fn(i64, i64) -> i64;
```

## 7.4 Lambda

```rust
let add = fn(a: i64, b: i64) -> i64 {
    return a + b;
};
```

## 7.5 Closures

显式捕获：

```rust
let factor: i64 = 10;

let multiply = fn[factor](x: i64) -> i64 {
    return x * factor;
};
```

第一版规则：

- 显式捕获。
- 默认不可变捕获。
- 可变捕获需要显式引用。
- 不支持复杂的隐式捕获推导。

# 8. Control Flow

## 8.1 If / Else

```rust
if x > 10 {
    print("large");
} else if x > 5 {
    print("medium");
} else {
    print("small");
}
```

## 8.2 While

```rust
let mut i: i64 = 0;

while i < 10 {
    i += 1;
}
```

## 8.3 For

```rust
for i in 0..10 {
    print(i);
}
```

数组：

```rust
for item in values {
    print(item);
}
```

## 8.4 Loop Control

```rust
break;
continue;
return;
```

不支持多种重复循环结构。

# 9. Pattern Matching

```rust
match status {
    Status.Idle => {
        print("idle");
    },
    Status.Running => {
        print("running");
    },
    Status.Finished => {
        print("finished");
    },
    Status.Failed => {
        print("failed");
    },
}
```

规则：

- 必须 exhaustive。
- 不允许隐式 fallthrough。
- 支持 Enum 构造器匹配。
- 支持简单变量绑定。
- 暂不支持复杂嵌套模式和任意 Guard 表达式。

# 10. Generics

## 10.1 Generic Struct

```rust
struct Pair<T> {
    first: T;
    second: T;
}
```

## 10.2 Generic Function

```rust
fn identity<T>(value: T) -> T {
    return value;
}
```

## 10.3 Multiple Generic Parameters

```rust
struct Map<K, V> {
    // Internal implementation
}
```

## 10.4 Generic Constraints

```rust
fn maximum<T: Comparable>(a: T, b: T) -> T {
    if Comparable.compare(&a, &b) > 0 {
        return a;
    }

    return b;
}
```

## 10.5 Generic Compilation

采用 Hybrid Generic Compilation：

- 模块内部优先 Monomorphization。
- 跨模块允许 Type Erasure。
- 使用 Dictionary Passing 或稳定接口实现动态泛型调用。
- 编译器缓存泛型实例。
- 公共 ABI 不暴露编译器私有泛型布局。

第一版不支持：

- Higher-Kinded Types
- Specialization
- 复杂递归 Trait Bounds
- 任意 Blanket Implementations

# 11. Traits

## 11.1 Trait Declaration

```rust
trait Drawable {
    fn draw(value: &Self) -> void;
}
```

## 11.2 Trait Implementation

```rust
struct Circle {
    radius: f64;
}

impl Drawable for Circle {
    fn draw(value: &Circle) -> void {
        print("Circle");
    }
}
```

## 11.3 Multiple Traits

```rust
impl Comparable for Circle {
    // Implementation
}

impl Serializable for Circle {
    // Implementation
}
```

允许一个 Struct 实现多个 Trait。

## 11.4 Trait Bounds

```rust
fn render<T: Drawable>(value: T) -> void {
    Drawable.draw(&value);
}
```

## 11.5 Dynamic Dispatch

显式使用 dyn：

```rust
let item: dyn Drawable;
```

动态分发使用稳定 Witness Table / VTable ABI。

第一版不支持：

- Trait Inheritance
- Associated Types
- Specialization
- Blanket Implementations
- 默认 Trait 方法

# 12. Ownership and Memory Management

采用 Ownership + Borrow Checking + RAII。

## 12.1 Ownership

非 Copy 类型默认 Move。

```rust
let a = User { ... };
let b = a;
```

此后不能继续使用 a。

## 12.2 Copy

基础 Copy 类型允许复制。

## 12.3 References

不可变引用：

```rust
fn calculate(value: &i64) -> i64 {
    return *value * 2;
}
```

可变引用：

```rust
fn increment(value: &mut i64) -> void {
    *value += 1;
}
```

调用：

```rust
let mut x: i64 = 10;
increment(&mut x);
```

## 12.4 Lifetimes

支持生命周期检查。

```rust
fn first<'a>(a: &'a i64) -> &'a i64 {
    return a;
}
```

局部生命周期尽量自动推导。

复杂公共接口允许显式生命周期标注。

## 12.5 Pointers

```rust
let ptr: *i64;
```

原始指针解引用必须位于 unsafe 块内。

## 12.6 Memory Allocation

```rust
let ptr = alloc<i64>();
free(ptr);
```

资源释放遵循 RAII。

自定义析构机制通过受限制的 Drop 接口实现。

# 13. Effect System

Effect 是函数签名的一部分。

## 13.1 Pure

```rust
fn add(a: i64, b: i64) -> i64
    effect pure
{
    return a + b;
}
```

## 13.2 Single Effect

```rust
fn read_file(path: string) -> string
    effect [io]
{
    return io.read(path);
}
```

## 13.3 Multiple Effects

```rust
fn download(url: string) -> Bytes
    effect [network, io]
{
    return http.get(url);
}
```

## 13.4 Built-in Effects

| Effect | Description |
|---|---|
| pure | 无可观察副作用 |
| io | 文件和终端 I/O |
| network | 网络访问 |
| state | 外部状态修改 |
| alloc | 动态内存分配 |
| process | 进程和系统调用 |
| unsafe | 不安全操作 |
| time | 时间访问 |
| random | 随机数访问 |
| ffi | 外部函数接口 |

## 13.5 Effect Rules

- Effect 必须静态检查。
- 私有函数允许编译器内部推导。
- 公共函数必须显式声明。
- 调用链 Effect 自动传播。
- 不允许隐藏未声明 Effect。
- Effect 集合必须进入公共模块接口元数据。

## 13.6 Third-party Effect Verification

编译器必须支持检查第三方依赖的 Effect。

验证方式：

1. 检查源代码调用图。
2. 检查声明与实际 Effect。
3. 检查依赖的 Effect 传播。
4. 检查公共接口 Metadata。
5. 对不可信 Binary 使用运行时 Sandbox。

签名只能验证 Metadata 来源，不能单独证明行为正确。

# 14. Constraints

Constraint 分为 Type Constraint 和 Compile-time Value Constraint。

## 14.1 Type Constraint

```rust
fn process<T: Serializable>(value: T) -> Bytes {
    return Serializable.serialize(&value);
}
```

多个约束：

```rust
fn process<T: Serializable + Comparable>(value: T) -> void {
}
```

## 14.2 Value Constraint

```rust
fn create_array<const N: usize>()
    where N > 0
    -> [i64; N]
{
    // Implementation
}
```

第一版 Value Constraint 只针对编译期常量和可静态验证的表达式。

运行时输入条件属于 Contract，而不是编译期 Constraint。

# 15. Contract System

## 15.1 Requires

```rust
fn divide(a: i64, b: i64) -> i64
    contract {
        requires b != 0;
    }
{
    return a / b;
}
```

## 15.2 Ensures

```rust
fn increment(value: i64) -> i64
    contract {
        ensures result == value + 1;
    }
{
    return value + 1;
}
```

## 15.3 Old Values

```rust
fn withdraw(account: &mut Account, amount: u64) -> bool
    contract {
        requires amount > 0;
        requires account.balance >= amount;

        ensures result == true
            => account.balance == old(account.balance) - amount;
    }
{
    account.balance -= amount;
    return true;
}
```

## 15.4 Invariant

```rust
struct Account {
    balance: u64;
}
invariant {
    balance >= 0;
}
```

## 15.5 Contract Modes

- Static：尝试编译期证明。
- Runtime：生成运行时检查。
- Off：关闭运行时检查。

Contract 表达式必须遵循受限的纯表达式规则。

复杂形式化证明交给独立验证工具，不要求普通编译器完成完整定理证明。

# 16. Async / Await

## 16.1 Async Function

```rust
async fn download(url: string) -> Bytes
    effect [network, io]
{
    let response = await http.get(url);
    return response.body;
}
```

## 16.2 Await

```rust
let response = await http.get(url);
```

Await 只能在 Async 函数中使用。

## 16.3 Async Without External Effects

```rust
async fn calculate() -> i64
    effect pure
{
    return 100 + 200;
}
```

Async 不等于 Effect。

## 16.4 Async Generics

```rust
async fn fetch<T: Serializable>(url: string) -> T
    effect [network, io]
{
    let response = await http.get(url);
    return json.deserialize<T>(response.body);
}
```

## 16.5 Async Compilation

- Async 函数 Lower 为状态机。
- Future 类型由编译器管理。
- Scheduler 由 Runtime 提供。
- Future 内部布局不进入公共 ABI。
- 公共 ABI 使用稳定 Async Handle。
- Async Cancellation 必须具有明确语义。
- 第一版限制可变引用跨越 Await。

# 17. Error Handling

不支持 Exceptions。

使用 Enum：

```rust
enum FileResult {
    Success(string),
    NotFound,
    PermissionDenied,
}
```

调用：

```rust
match io.read_file("data.txt") {
    FileResult.Success(content) => {
        print(content);
    },
    FileResult.NotFound => {
        print("not found");
    },
    FileResult.PermissionDenied => {
        print("permission denied");
    },
}
```

Option 和 Result 可以由标准库提供。

第一版暂不提供 `?` 错误传播语法。

# 18. Concurrency

并发能力主要由标准库提供。

```rust
let task = thread.spawn(worker);
thread.join(task);
```

Async：

```rust
let task = async_work();
let result = await task;
```

支持：

- Threads
- Async Tasks
- Channels
- Mutex
- Atomic
- Shared Memory
- Process APIs

线程安全通过 Ownership、Trait 和标准库同步原语实现。

# 19. Capability and Security

Effect 负责描述行为，Capability 负责提供实际资源访问能力。

例如：

```rust
fn read_data(fs: &FileSystem) -> string
    effect [io]
{
    return fs.read("data.txt");
}
```

项目可以定义权限策略：

```rust
effect_policy {
    allow [io, network, alloc];
    deny [process, unsafe];
}
```

编译器执行静态权限检查。

不可信第三方代码还必须使用 OS 权限和 Runtime Sandbox。

# 20. Unsafe

```rust
unsafe {
    let value = *ptr;
}
```

规则：

- Unsafe 必须显式。
- Unsafe 操作必须具有 unsafe Effect。
- Unsafe 代码仍然需要满足其他可检查的类型规则。
- 第三方 Unsafe 依赖必须显式报告。

# 21. FFI

允许声明外部 ABI：

```rust
extern "C" {
    fn puts(value: *u8) -> i32;
}
```

FFI 函数必须具有明确的外部 Effect 声明或受信任的接口描述。

不允许未经声明的隐式跨语言调用。

# 22. Operators

第一版只支持内置运算符。

| Category | Operators |
|---|---|
| Arithmetic | + - * / % |
| Comparison | == != < > <= >= |
| Logical | && || ! |
| Bitwise | & \| ^ ~ << >> |
| Assignment | = += -= *= /= |
| Range | .. |
| Reference | & * |
| Access | . :: |
| Generic | < > |
| Other | => |

禁止 Operator Overloading。

# 23. Attributes

使用统一的 Attribute 语法：

```rust
@inline
fn calculate(x: i64) -> i64 {
    return x * 2;
}
```

建议支持：

- @inline
- @noinline
- @cold
- @deprecated
- @test
- @abi(frozen)
- @abi(resilient)

Attribute 不应该成为大量新语法的入口。

# 24. Compile-time Features

第一版支持：

- const
- 常量表达式
- 编译期类型检查
- 泛型实例化
- 常量折叠
- 编译期数组长度

完整 Comptime、宏和任意编译期代码执行暂缓。

# 25. ABI Design

Saq 使用稳定 Module ABI。

公共接口必须明确：

- Calling Convention
- Symbol Naming
- Primitive Layout
- Struct Layout
- Ownership Transfer
- Memory Allocator Protocol
- Error Representation
- Async Handle
- Trait Witness Table
- Effect Metadata
- ABI Version

规则：

1. 不暴露私有泛型实例布局。
2. 不暴露 Async 状态机布局。
3. 不暴露编译器内部 IR。
4. 公共 Struct 默认采用 Resilient ABI。
5. Frozen Struct 显式固定布局。
6. Trait 动态分发使用稳定 Witness Table。
7. Effect 元数据进入 Module Interface。
8. Contract 元数据可以独立存储。
9. 所有跨模块调用必须符合 ABI 版本规则。

# 26. Explicitly Excluded Features

第一版不支持：

- Class
- Inheritance
- Operator Overloading
- Implicit Conversion
- Implicit Import
- Exceptions
- Complex Macros
- Higher-Kinded Types
- Associated Types
- Trait Inheritance
- Specialization
- Blanket Implementations
- Dependent Types
- Complex Pattern Matching
- Implicit Closure Capture
- Unrestricted Compile-time Execution

# 27. Compiler Architecture

```text
Source Files
    |
    v
Lexer
    |
    v
Parser
    |
    v
AST
    |
    v
Name Resolver
    |
    v
Type Checker
    |
    v
Trait Checker
    |
    v
Constraint Checker
    |
    v
Effect Checker
    |
    v
Ownership / Borrow Checker
    |
    v
Contract Analyzer
    |
    v
HIR / MIR
    |
    v
Optimization
    |
    v
LLVM Backend
    |
    v
Native Binary
```

每个阶段必须有明确的输入、输出和缓存边界。

# 28. Design Priorities

Saq 的优先级：

1. Lexer 和 Parser 必须简单。
2. Type Checker 必须确定性强。
3. Module Interface 必须独立。
4. Public ABI 必须稳定。
5. Effect 和 Constraint 必须静态检查。
6. Ownership 和 Borrow Checking 必须可预测。
7. Async 必须可以 Lower 为明确状态机。
8. Contract 不应强制依赖完整定理证明。
9. 每个文件和编译 Action 应当可以独立缓存。
10. 所有公共接口必须适合 Agent 自动理解和生成。

---

**Saq v0.1 核心定位：**

一门具有 C 级别语法简洁度、Go 级别工程清晰度、Odin 式数据导向设计、Zig 式显式编译期能力和 Rust 式静态安全机制的通用原生编译语言。

语言表面保持极简，复杂性主要由编译器、标准库和独立验证工具承担。



上面的规格已经形成完整的语法框架，但有五个问题不能仅靠语法决定，需要在正式冻结 v0.1 前确定。
问题	我的建议	重要程度
Trait 的 ABI	稳定 Witness Table	极高
Async ABI	Opaque Async Handle	极高
Generics ABI	Hybrid：单态化 + 类型擦除	极高
Ownership ABI	明确跨模块所有权转移和 Allocator	极高
Effect ABI	公共接口保留 Effect Metadata	高