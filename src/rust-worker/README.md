# Windows Rust Worker

`WeReadWorker.exe` 是 [Rust GUI](../rust-gui/) 启动的独立进程。两端通过标准输入输出通信，共用 [rust-layout](../rust-layout/) 对导出目录、断点和文件权限的定义。Python 版本供对照和回归测试。

## 入口和模块

| 位置 | 职责 |
|---|---|
| `src/bin/worker.rs`、`src/logger.rs` | 命令行、常驻协议、事件及退出状态 |
| `src/commands.rs`、`src/engine.rs` | 登录检查、搜索、书架、书目与章节、限流、断点查找和锁 |
| `src/login.rs`、`src/creds.rs` | 扫码、验证码、会话保存和 DPAPI |
| `src/http_client.rs`、`src/lua_rt.rs` | HTTP 客户端与 Lua 模块加载 |
| `src/export.rs`、`src/export/` | 逐章导出、资源归属、续传和成品发布 |
| `src/images.rs`、`src/appendix.rs` | 图片、划线、附录和 EPUB 打包 |
| `src/verify.rs`、`src/verify/` | 离线校验、阅读顺序、目录、资源、附录链接和损坏样本测试 |

## 本地构建与调试

在仓库根目录使用 Windows x64 MSVC 开发终端。工具链及完整安装包流程见[开发与构建](../../README.md#开发与构建)。

```powershell
$env:CL = '/MD'
$manifest = 'src/rust-worker/Cargo.toml'
cargo fmt --manifest-path $manifest --all --check
cargo clippy --locked --manifest-path $manifest --package weread-export-layout --all-targets -- -D warnings
cargo clippy --locked --manifest-path $manifest --all-targets -- -D warnings
cargo test --locked --manifest-path $manifest
cargo build --locked --release --manifest-path $manifest --bin weread-worker
cargo run --locked --manifest-path $manifest --bin weread-worker -- --help
```

`--version`、`--help` 和 `--verify-exports <下载根目录>` 可离线使用。联网调试前，用 `WEREAD_PRIVATE` 隔离账号与测试数据，显式指定经核实的 `WEREAD_PLUGIN_DIR`。插件目录无效时会报错。请勿将插件或账号信息加入仓库。

## 与 GUI 的约定

- `--serve` 预加载运行时并发送 `ready`。有效请求使用唯一 ID，依次产生 `begin`、业务输出、`done` 或 `error`，最后用 `end` 返回退出码。启动失败可返回 `fatal`。
- `--login` 独立处理扫码和验证码。GUI 取消登录或切换账号后应忽略旧请求返回的事件。
- `--probe-book` 成功时输出 `PROBE_OK;` 开头的行。手动检查到此结束。单书自动预检通过后才启动导出，队列直接逐本导出。`--jobs` 只接受 `1`。
- 导出完成需要成功退出、有效的 `DONE` 路径以及匹配的本机 EPUB 和清单。`OMISSIONS` 描述缺图等情况。正文不完整时应保留断点。
- `--verify-exports` 输出每项 `VERIFY_FAIL` 和一行 `VERIFY_SUMMARY ok=N fail=M`。空目录返回两个零。校验失败时进程以非零状态退出。

## 文件保护和校验范围

导出前核对成品目录及相邻断点。`.export-lock-guard` 串行化锁操作，`export.lock` 记录书籍和进程信息。不得仅凭目录后缀认定归属。新断点记录图片信息，新清单记录成品摘要。旧断点中无法由章节引用确认的图片会阻止自动复用或清理。

离线校验面向本项目的导出结构。单个文本资源上限 16 MiB，其他资源 64 MiB，总解压量 1 GiB，ZIP 条目数 50,000，图片解码内存预算 256 MiB。超限或 ZIP64 文件会被拒绝。遇到这类错误时先核实限制，再判断文件有无损坏。
