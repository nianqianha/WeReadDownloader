# rust-gui

WeReadDownloader 的 Rust 桌面界面（`WeReadDesktop.exe`，eframe/egui）。
通过 stdio 行协议驱动同级的 `WeReadWorker.exe`，负责：

- 搜索、书架、书籍详情、二维码/验证码登录与退出登录；
- 下载工坊、串行下载队列、暂停与继续、进度/错误/缺失提示；
- 本地成品扫描、删除/删想法；
- 运行记录、技术日志、存储占用统计；
- 设置（标注/译文/打开目录/更新检查）与 `ui-prefs.json` 兼容；
- 应用内更新（GitHub Releases API 检查并校验 Setup.exe 摘要）。

## 构建与测试

在仓库根目录使用 Windows x64 MSVC 开发终端。环境准备见[开发与构建](../../README.md#开发与构建)。

```powershell
$env:CL = '/MD'
$manifest = 'src/rust-gui/Cargo.toml'
python src/tools/check_rust.py gui
cargo build --locked --release --manifest-path $manifest --bin WeReadDesktop
```

打包请使用仓库根目录的 `python src/tools/package_gui.py`，产物在
`release-fresh/WeReadDesktop/`。安装包布局仍为 `WeReadDesktop/WeReadDesktop.exe`
与 `WeReadWorker/WeReadWorker.exe`。

界面偏好沿用 `%LOCALAPPDATA%\WeReadDesktop\ui-prefs.json` 与
`weread-live-settings.lua` / `session-cookies.json`，与旧版 Python GUI 兼容。
