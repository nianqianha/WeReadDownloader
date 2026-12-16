# rust-worker

WeReadDownloader 的 Rust 下载引擎（`WeReadWorker.exe`），替代原有 Python worker。
GUI 仍通过 stdio 行协议驱动它：`--serve`、`--login`、导出参数、`DONE/EPUB/OMISSIONS/FAILED` 行。
与 Python 参考实现（`src/weread/weread_worker.py`）在离线 mock 服务上逐文件验证过：
命令输出、导出 EPUB/manifest/reviews/缓存、`--serve` 事件流、登录事件与 DPAPI 会话互读均一致。

## 模块

| 文件 | 职责 |
|---|---|
| `src/bin/worker.rs` | CLI 参数解析、`--serve` 常驻协议、`--login` 入口 |
| `src/engine.rs` | WeRead 网关/分片协议、注解获取、书目/书架/搜索、断点与限流 |
| `src/export.rs` | 整本导出、图片/附录集成、manifest/omissions |
| `src/appendix.rs` | 「注释和想法」附录与 EPUB 打包（纯字符串复刻 lxml 序列化） |
| `src/images.rs` | 图片包（zip/tar.gz）提取、远程图下载、SHA-256 去重、死链缓存 |
| `src/lua_rt.rs` | mlua（LuaJIT vendored）加载 `weread.koplugin` 的 6 个 Lua 模块 |
| `src/creds.rs` | Lua 凭证表解析、DPAPI `session-cookies.json` 读写 |
| `src/http_client.rs` | reqwest blocking 客户端、手动 cookie/重定向、状态码映射 |
| `src/login.rs` | 扫码登录 + OTP + API Key 获取 + 会话保存 |
| `src/commands.rs` | `--check-auth` / `--search` / `--book-info` / `--shelf` / `--probe-book` |
| `src/logger.rs` | CLI 行输出与 `--serve` 的 `{"id","line"}` 捕获 |

## 构建与测试

```
cargo build --release --manifest-path src/rust-worker/Cargo.toml --bin weread-worker
cargo test --manifest-path src/rust-worker/Cargo.toml
cargo clippy --manifest-path src/rust-worker/Cargo.toml --all-targets -- -D warnings
```

Windows GNU 工具链下，如果仓库路径含非 ASCII 字符（如 `各类`），请把
`CARGO_TARGET_DIR` 指向纯 ASCII 目录（`src/tools/package_worker.py` 已自动处理）；
MSVC 工具链无此限制。打包请使用仓库根目录的 `python src/tools/package_worker.py`，
产物在 `release-fresh/WeReadWorker/`（`WeReadWorker.exe` + `kindle_data/…/weread.koplugin` + 许可）。

## 已知限制

- `--jobs` 1–4 使用多线程并发抓取章节；图片状态与断点状态在共享锁下更新。
- 导出锁使用 `.export-lock-guard` 文件锁（防止并发抢锁）并校验 `export.lock` 中的 PID 与进程启动时间。
- Windows ACL 日志可能因环境中的 `whoami`/`icacls` 可用性不同而与 Python worker 略有差异（stdout 与产物一致）。
- GUI 仍由 Python（CustomTkinter）提供，通过 stdio 驱动本 worker。
