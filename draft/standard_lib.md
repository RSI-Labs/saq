Standard Library — 完整功能与 API Specification
下面将之前确定的 18 个官方 Standard Libraries 展开成具体模块、子模块、类型和函数清单。

这次以正式设计标准库为目标，而不是简单列举功能。

设计原则：
1. 参考 C++、Go、Rust、Python、Java 的成熟标准库。
2. 覆盖通用编程语言必需的基础能力，不引入应用框架。
3. 所有模块具有明确的依赖关系。
4. 优先提供静态类型、泛型、零成本抽象和零拷贝接口。
5. API 尽可能统一，避免相同功能在不同模块重复实现。
6. 支持同步和异步 API。
7. 支持跨平台。
8. 所有公共接口考虑稳定 Module ABI。
9. 允许模块独立编译、缓存、升级和分发。
考虑到 Saqima 已经选择稳定 Module ABI、Hybrid Generics，并保留 Ownership、Effect 和 Async/Await，以下设计会尽量避免将编译器内部类型直接暴露给外部模块。

说明： 下列函数名是建议的 API 名称，函数签名、泛型参数和具体错误类型仍需在语言语法冻结后确定。

1. core — 核心基础库
P0 · 必须最先实现
负责整个语言最基础的类型、内存和运行时接口。
1.1 primitive — 基础类型
类型	功能
bool	布尔值
i8/i16/i32/i64/i128	有符号整数
u8/u16/u32/u64/u128	无符号整数
f32/f64	浮点数
usize/isize	平台相关整数
char	Unicode Scalar Value
void	无返回值
never	不可返回类型

1.2 option — 可选类型
核心类型：Option<T>。
- is_some()：是否有值
- is_none()：是否为空
- unwrap()：提取值
- unwrap_or(default)：提供默认值
- unwrap_or_else(fn)：通过函数提供默认值
- map(fn)：转换内部值
- map_or(default, fn)：转换或返回默认值
- and_then(fn)：链式转换
- filter(fn)：条件过滤
- take()：提取并清空
- replace(value)：替换内部值
- expect(message)：为空时触发 Panic
- flatten()：展开嵌套 Option
- zip(other)：组合两个 Option
1.3 result — 错误结果
核心类型：Result<T, E>。
- is_ok()
- is_err()
- unwrap()
- unwrap_err()
- expect(message)
- unwrap_or(default)
- unwrap_or_else(fn)
- map(fn)
- map_err(fn)
- and_then(fn)
- or_else(fn)
- inspect(fn)
- transpose()
- flatten()
- ok()
- err()
1.4 memory — 内存管理
- allocate(layout)
- deallocate(ptr, layout)
- reallocate(ptr, old_layout, new_layout)
- copy(dst, src, size)
- copy_nonoverlapping(dst, src, size)
- move(dst, src, size)
- set(ptr, value, size)
- zero(ptr, size)
- compare(ptr_a, ptr_b, size)
- align_up(value, alignment)
- size_of<T>()
- align_of<T>()
- offset_of<T>(field)
- layout_of<T>()
1.5 alloc — 分配器
提供统一 Allocator Interface。
- Allocator.allocate()
- Allocator.deallocate()
- Allocator.reallocate()
- GlobalAllocator
- SystemAllocator
- ArenaAllocator
- PoolAllocator
- BumpAllocator
- FixedAllocator
1.6 ptr — 指针
- null()
- is_null()
- as_ref()
- as_mut()
- offset()
- cast<T>()
- read()
- write(value)
- swap(other)
- replace(value)
- take()
1.7 slice — 切片
- len()
- is_empty()
- first()
- last()
- get(index)
- get_mut(index)
- split_at(index)
- chunks(size)
- windows(size)
- contains(value)
- starts_with(value)
- ends_with(value)
- iter()
- iter_mut()
- as_ptr()
1.8 convert — 类型转换
- to<T>(value)
- try_to<T>(value)
- from<T>(value)
- try_from<T>(value)
- as<T>(value)
- bitcast<T>(value)
- transmute<T>(value)（Unsafe）
1.9 compare、hash、clone
Compare
- eq(a, b)
- ne(a, b)
- lt(a, b)
- le(a, b)
- gt(a, b)
- ge(a, b)
- compare(a, b)
Hash
- hash(value)
- hash_with(value, hasher)
- hash_bytes(data)
- finish()
Clone
- clone(value)
- clone_from(dst, src)
- copy(value)
1.10 type — 类型系统支持
- type_name<T>()
- type_id<T>()
- is_same<T, U>()
- is_sized<T>()
- type_size<T>()
- type_alignment<T>()
- type_layout<T>()
1.11 panic 和 assert
- panic(message)
- panic_any(value)
- set_panic_handler(handler)
- assert(condition)
- assert_eq(a, b)
- assert_ne(a, b)
- unreachable()
- todo()
- unimplemented()
1.12 fmt — 格式化
- format(template, args)
- format_to(writer, template, args)
- display(value)
- debug(value)
- hex(value)
- binary(value)
- octal(value)
- lower_hex(value)
- upper_hex(value)
- parse<T>(string)

2. collections — 集合与容器
P0
所有集合应支持泛型、迭代器、必要的容量管理和自定义 Allocator。
子模块	类型	主要功能
vector	Vector<T>	动态数组
array	Array<T,N>	固定长度数组
deque	Deque<T>	双端队列
list	LinkedList<T>	双向链表
queue	Queue<T>	FIFO
stack	Stack<T>	LIFO
heap	BinaryHeap<T>	优先队列
hashmap	HashMap<K,V>	哈希映射
hashset	HashSet<T>	哈希集合
btreemap	BTreeMap<K,V>	有序映射
btreeset	BTreeSet<T>	有序集合
bitset	BitSet	位集合
ringbuffer	RingBuffer<T>	环形缓冲区

2.1 Vector
- new()
- with_capacity(capacity)
- len()
- capacity()
- is_empty()
- reserve(additional)
- shrink_to_fit()
- push(value)
- pop()
- insert(index, value)
- remove(index)
- swap_remove(index)
- clear()
- truncate(length)
- resize(length, value)
- get(index)
- get_mut(index)
- first()
- last()
- contains(value)
- extend(iterable)
- append(other)
- drain(range)
- retain(predicate)
- dedup()
- sort()
- reverse()
- as_slice()
- as_mut_slice()
- into_iter()
2.2 HashMap
- new()
- with_capacity(capacity)
- insert(key, value)
- get(key)
- get_mut(key)
- get_or_insert(key, value)
- get_or_insert_with(key, fn)
- contains_key(key)
- remove(key)
- remove_entry(key)
- entry(key)
- keys()
- values()
- values_mut()
- iter()
- clear()
- reserve(capacity)
- shrink_to_fit()
- len()
- is_empty()
2.3 其他容器
每种容器至少提供以下统一能力：
- 创建和初始化。
- 插入和删除。
- 查询和修改。
- 容量管理。
- 迭代访问。
- 清空和释放。
- 转换为其他容器。
2.4 并发容器
官方建议只额外提供两个通用类型：
- ConcurrentHashMap<K,V>
- ConcurrentQueue<T>
更复杂的无锁数据结构可以放在扩展 Package 中。

3. iter — 迭代器和算法接口
P0
建议独立于 Collections，因为算法应该可以作用于数组、切片、容器和自定义数据源。
3.1 Iterator
核心接口：
- next()
- size_hint()
- count()
- last()
- nth(index)
- advance_by(count)
- collect<T>()
- fold(initial, fn)
- reduce(fn)
- for_each(fn)
- all(predicate)
- any(predicate)
- find(predicate)
- position(predicate)
- min()
- max()
- sum()
- product()
3.2 Iterator Adapters
功能	函数
转换	map(fn)
过滤	filter(fn)
条件映射	filter_map(fn)
跳过	skip(n)
获取前 N 个	take(n)
条件跳过	skip_while(fn)
条件获取	take_while(fn)
组合	chain(other)
配对	zip(other)
索引	enumerate()
分块	chunks(n)
滑动窗口	windows(n)
去重	unique()
展开	flatten()
扁平映射	flat_map(fn)
反向	rev()
扫描	scan(state, fn)
分组	chunk_by(fn)

3.3 Range
- range(start, end)
- range_inclusive(start, end)
- step_by(step)
- contains(value)
- len()
- is_empty()
3.4 Sorting 和 Searching
- sort()
- sort_by(compare)
- sort_unstable()
- binary_search(value)
- binary_search_by(compare)
- partition(predicate)
- select_nth(index)
- reverse()
- shuffle(rng)
3.5 Set Algorithms
- union(a, b)
- intersection(a, b)
- difference(a, b)
- symmetric_difference(a, b)
- is_subset(a, b)
- is_disjoint(a, b)
3.6 Parallel Iterator
可选执行策略：
- parallel_map(fn)
- parallel_filter(fn)
- parallel_for_each(fn)
- parallel_reduce(fn)
- parallel_sort()
由 thread 提供调度能力，iter 提供算法接口。

4. string — 字符串和文本
P0
4.1 String
核心类型：String、StringView。
- new()
- from(str)
- with_capacity(n)
- len()
- is_empty()
- capacity()
- clear()
- push(char)
- push_str(str)
- insert(index, str)
- remove(index)
- replace(old, new)
- replace_range(range, str)
- truncate(length)
- reserve(size)
- shrink_to_fit()
- contains(str)
- starts_with(str)
- ends_with(str)
- find(str)
- rfind(str)
- split(delimiter)
- split_once(delimiter)
- lines()
- trim()
- trim_start()
- trim_end()
- to_lowercase()
- to_uppercase()
- repeat(count)
- reverse()
- chars()
- bytes()
- graphemes()
4.2 StringView
- new(data, length)
- len()
- is_empty()
- as_bytes()
- slice(range)
- starts_with(str)
- ends_with(str)
- contains(str)
- find(str)
- split(delimiter)
4.3 Unicode
- decode_utf8(bytes)
- encode_utf8(char)
- decode_utf16(bytes)
- encode_utf16(char)
- normalize_nfc(str)
- normalize_nfd(str)
- is_alphabetic(char)
- is_numeric(char)
- is_whitespace(char)
- is_uppercase(char)
- is_lowercase(char)
- to_lowercase(char)
- to_uppercase(char)
4.4 Regex
- Regex.compile(pattern)
- is_match(text)
- find(text)
- find_all(text)
- captures(text)
- replace(text, replacement)
- replace_all(text, replacement)
- split(text)
4.5 Formatting
- format(template, args)
- format_number(value)
- format_float(value, precision)
- format_integer(value, radix)
- pad_left(str, width)
- pad_right(str, width)
- center(str, width)

5. math — 数学基础库
P0
5.1 基础数学函数
- abs(x)
- min(a,b)
- max(a,b)
- clamp(x,min,max)
- sign(x)
- sqrt(x)
- cbrt(x)
- pow(x,y)
- exp(x)
- exp2(x)
- log(x)
- log2(x)
- log10(x)
- floor(x)
- ceil(x)
- round(x)
- trunc(x)
- fract(x)
- fmod(x,y)
- hypot(x,y)
5.2 三角函数
- sin(x)
- cos(x)
- tan(x)
- asin(x)
- acos(x)
- atan(x)
- atan2(y,x)
- sinh(x)
- cosh(x)
- tanh(x)
- degrees(x)
- radians(x)
5.3 浮点数
- is_nan(x)
- is_infinite(x)
- is_finite(x)
- is_normal(x)
- is_subnormal(x)
- next_up(x)
- next_down(x)
- epsilon<T>()
- infinity<T>()
- nan<T>()
5.4 Integer
- gcd(a,b)
- lcm(a,b)
- div_euclid(a,b)
- rem_euclid(a,b)
- checked_add(a,b)
- checked_sub(a,b)
- checked_mul(a,b)
- checked_div(a,b)
- saturating_add(a,b)
- saturating_mul(a,b)
- wrapping_add(a,b)
- wrapping_mul(a,b)
- count_ones(x)
- count_zeros(x)
- leading_zeros(x)
- trailing_zeros(x)
- rotate_left(x,n)
- rotate_right(x,n)
5.5 Random
- Random.new(seed)
- random_bool()
- random_integer(min,max)
- random_float()
- random_bytes(length)
- random_range(range)
- shuffle(array)
- sample(array,n)
注意：普通随机数与密码学安全随机数分离，后者由 crypto 提供。
5.6 Complex
- Complex.new(real, imaginary)
- real()
- imaginary()
- conjugate()
- magnitude()
- phase()
- sqrt()
- exp()
- log()
- pow(value)

6. io — 输入输出
P1
6.1 Reader
统一读取接口：
- read(buffer)
- read_exact(buffer)
- read_to_end()
- read_to_string()
- read_byte()
- read_bytes(count)
- read_line()
- read_until(delimiter)
- read_all()
6.2 Writer
- write(data)
- write_all(data)
- write_byte(byte)
- write_string(string)
- write_fmt(format, args)
- flush()
- close()
6.3 Buffer
- Buffer.new()
- with_capacity(size)
- len()
- capacity()
- clear()
- reserve(size)
- append(data)
- truncate(size)
- as_slice()
- into_bytes()
6.4 Buffered IO
- BufReader.new(reader)
- BufReader.fill_buf()
- BufReader.consume(count)
- BufReader.read_line()
- BufReader.read_until(delimiter)
- BufWriter.new(writer)
- BufWriter.write(data)
- BufWriter.flush()
- BufWriter.into_inner()
6.5 Stream 和 Pipe
- Pipe.new()
- Pipe.reader()
- Pipe.writer()
- Stream.copy(destination)
- Stream.read_all()
- Stream.write_all(data)
- Stream.chain(other)
- Stream.take(limit)
6.6 标准输入输出
- stdin()
- stdout()
- stderr()
- print(value)
- println(value)
- eprint(value)
- eprintln(value)
- read_line()
6.7 内存 IO
- MemoryReader.new(data)
- MemoryWriter.new()
- MemoryWriter.into_bytes()
- Cursor.new(data)
- Cursor.position()
- Cursor.seek(position)
6.8 异步 IO
提供对应的异步接口：
- read_async(buffer)
- read_exact_async(buffer)
- write_async(data)
- write_all_async(data)
- flush_async()
- copy_async(destination)
异步操作遵循 async 模块的 Future 和 Cancellation 机制。

7. fs — 文件系统
P1
7.1 File
- File.open(path)
- File.create(path)
- File.open_read(path)
- File.open_write(path)
- File.open_append(path)
- File.read(path)
- File.read_to_string(path)
- File.write(path, data)
- File.append(path, data)
- File.sync()
- File.sync_all()
- File.flush()
- File.close()
- File.metadata()
- File.set_len(length)
- File.set_permissions(permissions)
- File.lock()
- File.unlock()
7.2 Directory
- create_dir(path)
- create_dir_all(path)
- remove_dir(path)
- remove_dir_all(path)
- read_dir(path)
- list_dir(path)
- current_dir()
- set_current_dir(path)
- walk_dir(path)
- read_dir_recursive(path)
7.3 Path
- Path.new(path)
- join(path)
- parent()
- filename()
- extension()
- stem()
- is_absolute()
- is_relative()
- normalize()
- canonicalize()
- to_string()
- components()
- starts_with(path)
- ends_with(path)
7.4 File Operations
- copy(source, destination)
- rename(source, destination)
- remove_file(path)
- exists(path)
- is_file(path)
- is_dir(path)
- is_symlink(path)
- hard_link(source, destination)
- symlink(source, destination)
- read_link(path)
- metadata(path)
- modified_time(path)
- file_size(path)
7.5 File Watcher
- Watcher.new(path)
- watch(path)
- unwatch(path)
- next_event()
- events()
支持创建、修改、删除、重命名等文件事件。
7.6 Memory Mapping
- Mmap.open(path)
- Mmap.map(file)
- Mmap.map_readonly(file)
- Mmap.map_mut(file)
- Mmap.flush()
- Mmap.unmap()

8. os — 操作系统
8.1 Environment
- getenv(name)
- setenv(name, value)
- unsetenv(name)
- environ()
- args()
- args_os()
- current_exe()
- exit(code)
- abort()
8.2 Process
- Process.current()
- Process.spawn(command)
- Process.execute(command)
- Process.wait()
- Process.kill(signal)
- Process.terminate()
- Process.id()
- Process.parent_id()
- Process.status()
- Process.stdin()
- Process.stdout()
- Process.stderr()
8.3 System Information
- os_name()
- os_version()
- architecture()
- hostname()
- cpu_count()
- page_size()
- total_memory()
- available_memory()
- process_memory()
- uptime()
- boot_time()
8.4 Signal
- signal.register(handler)
- signal.unregister(signal)
- signal.raise(signal)
- signal.block(signal)
- signal.unblock(signal)
8.5 Dynamic Library
- Library.open(path)
- Library.symbol(name)
- Library.close()
- Library.is_loaded()
8.6 Platform
建议提供明确的平台命名空间：
os.linux
os.windows
os.macos
os.posix


提供平台特有的系统能力，但不强制所有操作系统实现相同功能。

9. sync — 同步和原子操作
9.1 Mutex
- Mutex.new()
- lock()
- try_lock()
- unlock()
- is_locked()
提供 Guard<T>，通过 RAII 自动释放锁。
9.2 RWLock
- read_lock()
- write_lock()
- try_read_lock()
- try_write_lock()
- read_unlock()
- write_unlock()
9.3 Atomic
提供：

AtomicBool、AtomicI32、AtomicI64、AtomicU32、AtomicU64、AtomicUsize、AtomicPtr<T>。

公共函数：
- load(ordering)
- store(value, ordering)
- swap(value, ordering)
- compare_exchange(expected, desired, success_order, failure_order)
- compare_exchange_weak(...)
- fetch_add(value, ordering)
- fetch_sub(value, ordering)
- fetch_and(value, ordering)
- fetch_or(value, ordering)
- fetch_xor(value, ordering)
- fetch_max(value, ordering)
- fetch_min(value, ordering)
内存顺序：
- Relaxed
- Acquire
- Release
- AcqRel
- SeqCst
9.4 Semaphore
- Semaphore.new(count)
- acquire()
- try_acquire()
- release(count)
- available_permits()
9.5 Condvar
- wait(guard)
- wait_timeout(guard, duration)
- notify_one()
- notify_all()
9.6 Once
- Once.new()
- call_once(fn)
- is_completed()
9.7 Barrier 和 Latch
- Barrier.new(participants)
- Barrier.wait()
- Latch.new(count)
- Latch.count_down()
- Latch.wait()

10. thread — 线程和任务执行
10.1 Thread
- Thread.spawn(fn)
- Thread.current()
- Thread.id()
- Thread.name()
- Thread.set_name(name)
- Thread.join()
- Thread.detach()
- Thread.yield()
- Thread.sleep(duration)
- Thread.is_finished()
10.2 ThreadPool
- ThreadPool.new(worker_count)
- ThreadPool.execute(fn)
- ThreadPool.submit(fn)
- ThreadPool.spawn(fn)
- ThreadPool.resize(worker_count)
- ThreadPool.shutdown()
- ThreadPool.join()
- ThreadPool.worker_count()
10.3 Channel
提供以下类型：
- Channel<T>
- Sender<T>
- Receiver<T>
函数：
- channel(capacity)
- send(value)
- try_send(value)
- recv()
- try_recv()
- recv_timeout(duration)
- close()
- is_closed()
- capacity()
- len()
10.4 Channel 类型
类型	用途
MPSC	多生产者、单消费者
SPMC	单生产者、多消费者
MPMC	多生产者、多消费者
Broadcast	广播
Oneshot	一次性消息
Watch	最新状态通知

10.5 Task
- Task.spawn(fn)
- Task.join()
- Task.cancel()
- Task.is_finished()
- Task.result()
- Task.id()
10.6 并行工具
- parallel_for(range, fn)
- parallel_map(iterable, fn)
- parallel_reduce(iterable, fn)
- parallel_sort(array)
- work_stealing()

11. async — 异步编程
11.1 Future
核心类型：Future<T>。
- poll(context)
- is_ready()
- await_result()
- map(fn)
- then(fn)
- and_then(fn)
- timeout(duration)
- cancel()
注意：poll() 是运行时和 Future 实现接口，普通业务代码主要使用语言内建的 await。
11.2 Executor
- Executor.new()
- Executor.spawn(future)
- Executor.block_on(future)
- Executor.run()
- Executor.shutdown()
- Executor.worker_count()
11.3 Join
- join(future_a, future_b)
- join_all(futures)
- try_join(future_a, future_b)
- try_join_all(futures)
11.4 Select
- select(future_a, future_b)
- select_all(futures)
- select_biased(futures)
11.5 Timeout
- timeout(future, duration)
- sleep(duration)
- interval(duration)
- deadline(timestamp)
11.6 Cancellation
- CancellationToken.new()
- cancel()
- is_cancelled()
- cancelled()
- child_token()
11.7 Async Stream
- Stream.next()
- Stream.map(fn)
- Stream.filter(fn)
- Stream.take(n)
- Stream.collect()
- Stream.for_each(fn)
- Stream.buffered(n)
11.8 Runtime
提供：
- Single-thread Executor
- Multi-thread Executor
- I/O Executor
- Timer
- Task Scheduler
- Waker
- Cancellation Handler
重要 ABI 要求： 不允许把编译器生成的 Future 状态机布局作为跨模块 ABI。模块边界采用稳定的 Async Handle、Poll、Waker、Cancel、Destroy 接口。

12. net — 网络基础库
12.1 IP
- IpAddress.parse(string)
- IpAddress.is_ipv4()
- IpAddress.is_ipv6()
- IpAddress.is_loopback()
- IpAddress.is_private()
- IpAddress.is_multicast()
- IpAddress.to_string()
类型：
- IPv4
- IPv6
- IpAddress
- SocketAddress
12.2 TCP
- TcpListener.bind(address)
- TcpListener.accept()
- TcpListener.local_address()
- TcpListener.close()
- TcpStream.connect(address)
- TcpStream.read(buffer)
- TcpStream.write(data)
- TcpStream.flush()
- TcpStream.shutdown()
- TcpStream.peer_address()
- TcpStream.local_address()
- TcpStream.set_nodelay(value)
- TcpStream.set_timeout(duration)
12.3 UDP
- UdpSocket.bind(address)
- UdpSocket.connect(address)
- UdpSocket.send(data)
- UdpSocket.send_to(data, address)
- UdpSocket.recv(buffer)
- UdpSocket.recv_from(buffer)
- UdpSocket.local_address()
- UdpSocket.set_broadcast(value)
- UdpSocket.set_multicast(value)
12.4 DNS
- resolve(hostname)
- lookup_ip(hostname)
- lookup_ipv4(hostname)
- lookup_ipv6(hostname)
- reverse_lookup(address)
- resolve_async(hostname)
12.5 Socket
- Socket.new(domain, type, protocol)
- Socket.bind(address)
- Socket.connect(address)
- Socket.listen(backlog)
- Socket.accept()
- Socket.send(data)
- Socket.recv(buffer)
- Socket.set_option(option, value)
- Socket.close()
12.6 Network Interface
- interfaces()
- interface_by_name(name)
- interface_addresses()
- interface_is_up()
- interface_mac()

13. http — HTTP 和 Web 协议
13.1 URL
- Url.parse(string)
- Url.join(reference)
- Url.scheme()
- Url.host()
- Url.port()
- Url.path()
- Url.query()
- Url.fragment()
- Url.username()
- Url.password()
- Url.to_string()
13.2 HTTP Request
- Request.new(method, url)
- Request.set_header(name, value)
- Request.add_header(name, value)
- Request.set_body(body)
- Request.set_timeout(duration)
- Request.set_version(version)
13.3 HTTP Response
- Response.status()
- Response.headers()
- Response.body()
- Response.text()
- Response.json<T>()
- Response.bytes()
- Response.is_success()
- Response.is_redirect()
13.4 HTTP Client
- Client.new()
- Client.get(url)
- Client.post(url, body)
- Client.put(url, body)
- Client.patch(url, body)
- Client.delete(url)
- Client.head(url)
- Client.send(request)
- Client.set_timeout(duration)
- Client.set_proxy(proxy)
- Client.set_redirect_policy(policy)
提供同步和异步版本。
13.5 HTTP Server
- Server.new(address)
- Server.bind(address)
- Server.listen()
- Server.serve(handler)
- Server.route(method, path, handler)
- Server.middleware(handler)
- Server.shutdown()
13.6 HTTP 其他模块
模块	功能
headers	Header 处理
cookie	Cookie
multipart	Multipart Form
mime	MIME
websocket	WebSocket
tls	TLS
http2	HTTP/2
http3	HTTP/3

13.7 TLS
- TlsConfig.new()
- TlsConfig.set_certificates(certs)
- TlsConfig.set_private_key(key)
- TlsConfig.set_trusted_roots(roots)
- TlsStream.connect(stream, config)
- TlsStream.accept(stream, config)
- TlsStream.peer_certificate()
- TlsStream.close()

14. encoding — 编码和序列化
14.1 JSON
核心类型：
- JsonValue
- JsonObject
- JsonArray
- JsonNumber
- JsonString
- JsonBool
- JsonNull
函数：
- parse<T>(text)
- parse_value(text)
- parse_stream(reader)
- stringify(value)
- stringify_pretty(value)
- serialize<T>(value)
- deserialize<T>(text)
- to_bytes(value)
- from_bytes<T>(bytes)
JsonValue 操作：
- get(key)
- get_index(index)
- set(key, value)
- remove(key)
- contains(key)
- keys()
- values()
- as_string()
- as_integer()
- as_float()
- as_bool()
- as_array()
- as_object()
14.2 XML
- Xml.parse(text)
- Xml.parse_stream(reader)
- Xml.create()
- Xml.serialize(document)
- Xml.pretty_print(document)
节点操作：
- create_element(name)
- create_text(value)
- set_attribute(name, value)
- get_attribute(name)
- append_child(node)
- remove_child(node)
- find_element(name)
- find_all(name)
- text_content()
14.3 CSV
- CsvReader.new(reader)
- CsvReader.read_record()
- CsvReader.read_all()
- CsvWriter.new(writer)
- CsvWriter.write_record(record)
- CsvWriter.write_all(records)
- CsvWriter.flush()
支持：
- 自定义分隔符。
- Header。
- Quote 和 Escape。
- UTF-8。
- 流式读取。
- 大文件处理。
14.4 Binary Encoding
- encode<T>(value)
- decode<T>(bytes)
- read_integer(bytes, endian)
- write_integer(value, endian)
- read_float(bytes, endian)
- write_float(value, endian)
- read_varint(bytes)
- write_varint(value)
- read_string(bytes)
- write_string(value)
14.5 Base64
- base64_encode(bytes)
- base64_decode(text)
- base64url_encode(bytes)
- base64url_decode(text)
14.6 Hex
- hex_encode(bytes)
- hex_decode(text)
- hex_dump(bytes)
14.7 其他编码
- url_encode(text)
- url_decode(text)
- percent_encode(text)
- percent_decode(text)
14.8 Serialization Interface
建议定义统一序列化接口：
- serialize(writer)
- deserialize(reader)
- serialized_size()
- validate_schema(schema)
支持自定义类型序列化和反序列化。

15. compress — 压缩和归档
15.1 Compression Interface
- compress(data)
- decompress(data)
- compress_stream(reader, writer)
- decompress_stream(reader, writer)
- compress_bound(size)
- compression_level()
15.2 Gzip
- Gzip.compress(data)
- Gzip.decompress(data)
- GzipReader.new(reader)
- GzipWriter.new(writer)
- GzipWriter.finish()
15.3 Zlib / Deflate
- Zlib.compress(data)
- Zlib.decompress(data)
- Deflate.compress(data)
- Deflate.decompress(data)
15.4 Zstandard
- Zstd.compress(data, level)
- Zstd.decompress(data)
- ZstdReader.new(reader)
- ZstdWriter.new(writer)
- Zstd.dictionary(data)
15.5 ZIP
- ZipArchive.open(path)
- ZipArchive.create(path)
- ZipArchive.add_file(path)
- ZipArchive.add_directory(path)
- ZipArchive.extract(path)
- ZipArchive.extract_all(destination)
- ZipArchive.list()
- ZipArchive.remove(name)
- ZipArchive.close()
15.6 TAR
- TarArchive.create(path)
- TarArchive.open(path)
- TarArchive.append(file)
- TarArchive.extract(destination)
- TarArchive.list()
- TarArchive.finish()
建议第一版只实现 Gzip、Zlib、Deflate、ZIP、TAR。Zstd 可以作为官方可选模块。

16. crypto — 密码学
16.1 Hash
- sha256(data)
- sha512(data)
- sha3_256(data)
- sha3_512(data)
- blake3(data)
- crc32(data)
流式 Hash：
- Hasher.new()
- Hasher.update(data)
- Hasher.finalize()
- Hasher.reset()
16.2 HMAC
- hmac_sha256(key, data)
- hmac_sha512(key, data)
- hmac_verify(key, data, signature)
16.3 Key Derivation
- pbkdf2(password, salt, iterations)
- scrypt(password, salt, params)
- argon2(password, salt, params)
- hkdf(key, salt, info, length)
16.4 Symmetric Encryption
- Aes.encrypt(key, nonce, plaintext)
- Aes.decrypt(key, nonce, ciphertext)
- ChaCha20.encrypt(key, nonce, plaintext)
- ChaCha20.decrypt(key, nonce, ciphertext)
AEAD：
- aes_gcm_encrypt()
- aes_gcm_decrypt()
- chacha20_poly1305_encrypt()
- chacha20_poly1305_decrypt()
16.5 Asymmetric Encryption
- Rsa.generate_keypair(bits)
- Rsa.encrypt(public_key, data)
- Rsa.decrypt(private_key, data)
椭圆曲线：
- Ed25519.generate_keypair()
- Ed25519.sign(private_key, message)
- Ed25519.verify(public_key, message, signature)
- X25519.generate_keypair()
- X25519.exchange(private_key, public_key)
16.6 Random
- secure_random_bytes(length)
- secure_random_u32()
- secure_random_u64()
- secure_random_range(min, max)
16.7 Key Management
- Key.generate()
- Key.import(bytes)
- Key.export()
- Key.public_key()
- Key.private_key()
- Key.fingerprint()
- Key.destroy()
16.8 Constant Time
- constant_time_equal(a, b)
- constant_time_select(a, b, condition)
- secure_zero(memory)
安全要求：不安全算法不得作为新应用的默认选项；密码学接口必须有明确的 nonce 管理和密钥生命周期约束。

17. time — 时间和日期
17.1 Instant
用于计算时间间隔的单调时钟。
- Instant.now()
- elapsed()
- duration_since(other)
- checked_duration_since(other)
17.2 Duration
- Duration.new(seconds, nanoseconds)
- from_seconds(seconds)
- from_milliseconds(ms)
- from_microseconds(us)
- from_nanoseconds(ns)
- as_seconds()
- as_milliseconds()
- as_microseconds()
- as_nanoseconds()
- is_zero()
- saturating_add(other)
- saturating_sub(other)
17.3 Date
- Date.new(year, month, day)
- Date.today()
- year()
- month()
- day()
- weekday()
- day_of_year()
- is_leap_year()
- days_in_month()
- add_days(n)
- add_months(n)
- add_years(n)
17.4 DateTime
- DateTime.now()
- DateTime.utc_now()
- DateTime.parse(string)
- DateTime.from_timestamp(timestamp)
- to_timestamp()
- to_iso8601()
- to_timezone(zone)
- add(duration)
- subtract(duration)
- year()
- month()
- day()
- hour()
- minute()
- second()
- millisecond()
17.5 Timezone
- Timezone.utc()
- Timezone.local()
- Timezone.get(name)
- Timezone.offset()
- Timezone.name()
- Timezone.is_dst()
17.6 Timer
- Timer.new(duration)
- Timer.start()
- Timer.stop()
- Timer.reset()
- Timer.elapsed()
- Timer.wait()
17.7 Interval
- Interval.new(duration)
- Interval.next()
- Interval.reset()
- Interval.cancel()

18. test — 测试框架
P1
这一模块建议直接和 Saqima Compiler、Build Coordinator 集成。
18.1 Unit Test
- test(name, function)
- test_suite(name)
- before_each(function)
- after_each(function)
- before_all(function)
- after_all(function)
- skip(reason)
- ignore()
- should_panic()
- expected_failure()
18.2 Assertions
- assert(condition)
- assert_eq(actual, expected)
- assert_ne(actual, expected)
- assert_true(value)
- assert_false(value)
- assert_none(value)
- assert_some(value)
- assert_ok(value)
- assert_err(value)
- assert_contains(container, value)
- assert_throws(function)
- assert_approx_eq(actual, expected, tolerance)
18.3 Benchmark
- benchmark(name, function)
- benchmark_group(name)
- black_box(value)
- iterations(count)
- warmup(duration)
- measure(function)
- compare(benchmark_a, benchmark_b)
18.4 Mock
- Mock.new<T>()
- Mock.expect(method)
- Mock.return_value(value)
- Mock.return_error(error)
- Mock.call_count()
- Mock.verify()
- Mock.reset()
18.5 Fuzz Testing
- fuzz(name, function)
- fuzz_input()
- fuzz_bytes()
- fuzz_integer()
- fuzz_string()
- fuzz_seed(seed)
- fuzz_max_iterations(count)
- fuzz_timeout(duration)
- fuzz_minimize(input)
18.6 Property Testing
- property(name, function)
- for_all(generator, function)
- generate<T>()
- shrink(value)
- check_invariant(function)
18.7 Test Runner
- TestRunner.new()
- discover()
- run_all()
- run_test(name)
- run_parallel(worker_count)
- filter(pattern)
- set_timeout(duration)
- stop_on_failure()
- report()
- export_json()
- export_junit()
18.8 Coverage
- coverage.enable()
- coverage.disable()
- coverage.report()
- coverage.export(format)
- coverage.line_coverage()
- coverage.branch_coverage()
- coverage.function_coverage()


三十、官方工具链附属库
这三个不放入 18 个 Standard Libraries，但建议随 Saqima SDK 一起发行。
A. log — 日志
子模块	功能
logger	Logger 接口
level	Trace、Debug、Info、Warn、Error
format	日志格式化
filter	日志过滤
sink	日志输出目标
file	文件日志
json	JSON 结构化日志
rotation	日志轮转
context	日志上下文

主要函数：
- Logger.new()
- Logger.log(level, message)
- Logger.trace(message)
- Logger.debug(message)
- Logger.info(message)
- Logger.warn(message)
- Logger.error(message)
- Logger.set_level(level)
- Logger.set_output(writer)
- Logger.with_context(context)
- Logger.flush()
B. debug — 调试和性能分析
子模块	功能
backtrace	调用栈
stacktrace	堆栈信息
profiler	性能分析
cpu	CPU Profiling
memory	内存分析
heap	堆分析
leak	内存泄漏检测
symbol	符号解析
diagnostics	诊断信息

主要函数：
- backtrace.capture()
- backtrace.print()
- profiler.start()
- profiler.stop()
- profiler.snapshot()
- profiler.export()
- memory.snapshot()
- heap.snapshot()
- symbol.resolve(address)
- diagnostics.report(error)
C. cli — 命令行工具
子模块	功能
args	命令行参数
flags	参数 Flag
command	子命令
parser	参数解析
prompt	用户交互
color	终端颜色
progress	进度条
table	终端表格
completion	Shell 补全

主要函数：
- Command.new(name)
- Command.version(version)
- Command.description(text)
- Command.argument(name)
- Command.option(name)
- Command.flag(name)
- Command.subcommand(command)
- Command.parse(args)
- Command.execute()
- Prompt.input(message)
- Prompt.confirm(message)
- Progress.new(total)
- Progress.update(value)
- Table.new()
- Table.add_row(values)
- Table.render()

三十一、统一 API 设计规范
我建议所有标准库遵循相同的设计规则，否则不同 Agent 并行实现时容易出现大量 API 风格不一致的问题。
规则	设计要求
Naming	snake_case 函数名
Types	PascalCase 类型名
Constants	UPPER_SNAKE_CASE
Error	统一 Result<T,E>
Optional	统一 Option<T>
Async	使用统一 async/await
Memory	遵守 Ownership 和 Borrowing
Resource	RAII 自动释放
Iterator	统一 Iterator Interface
IO	统一 Reader / Writer
Allocator	支持显式分配器
ABI	不暴露不稳定编译器内部布局

同步和异步 API 的命名
例如：
File.read(path)
File.read_async(path)

TcpStream.connect(address)
TcpStream.connect_async(address)

Client.get(url)
Client.get_async(url)


不过，异步接口也可以直接返回 Future，再通过 await 使用，不必为所有函数复制两套名称。
错误处理规范
所有可能失败的系统操作使用：
Result<T, IOError>
Result<T, NetworkError>
Result<T, ParseError>


所有可能不存在的查询使用：
Option<T>


不要同时使用 null、异常、Result 三套机制表达相同的错误。

三十二、建议冻结的最终标准库目录
Saqima Standard Library v0.1
18 个官方 Library
Core specification

Foundation
core

collections

iter

string

math



System
io

fs

os

sync

thread

async



Communication
net

http



Data & Security
encoding

compress

crypto

time



Quality
test




Official SDK Tools
log

debug

cli



三十三、实现时最重要的三个问题
我建议在正式开始编写标准库之前，额外冻结三个规范。

1. API Specification

每个 Library 必须定义：
- 所有公开类型。
- 所有公开函数。
- 参数和返回值。
- Error Types。
- Generic Constraints。
- Effect Requirements。
- Sync / Async 行为。
- Ownership 和 Lifetime。
2. ABI Specification

尤其需要确定：
- 所有公开类型的布局。
- 泛型跨模块调用方式。
- 异步 Future 的稳定 ABI。
- Allocator 和内存释放责任。
- 错误类型跨模块传递方式。
- Trait Object 和 Callback ABI。
- 版本兼容策略。
3. Implementation Specification

每个 Library 必须明确：
- 依赖哪些其他 Library。
- 哪些部分用 Saqima 实现。
- 哪些部分需要平台系统调用。
- 哪些部分需要 Compiler Intrinsics。
- 哪些部分需要 LLVM 或 C ABI。
- 单元测试、Fuzz、Benchmark 要求。
- Artifact Cache Key 和构建配置。
我的建议：先将这份清单作为 Saqima Standard Library v0.1 的 API 候选清单，而不是直接冻结所有函数。 下一步应当先冻结 18 个模块之间的依赖图、公共类型和接口契约，再逐个生成可交给 Agent 实现的模块规格。