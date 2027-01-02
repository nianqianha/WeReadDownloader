# WeReadDownloader

把微信读书里的书导出成 EPUB。正文按章节抓取、可断点续传；划线留在正文，注释和想法按你选的方式收进书末附录；一次可以排队下载多本。

Windows 桌面程序由 Rust 图形界面和独立的 Worker 进程组成。

![下载工坊](docs/screenshots/01-workflow.png)

> 导出的内容版权归原作者和出版社，请只用于自己阅读。详见[免责声明](#免责声明)。

---

## 下载安装

Windows 10 / 11 64 位。到 [Releases](../../releases) 下载 `WeReadDownloader-Setup.exe`，关闭正在运行的下载任务后安装。安装包同时提供图形界面和下载组件。默认安装到 `C:\Program Files\WeReadDownloader`。仅为当前用户安装时，用 `/CURRENTUSER` 启动安装器，默认位置为 `%LOCALAPPDATA%\Programs\WeReadDownloader`。

程序升级或卸载后，用户数据仍留在原处。请把安装目录与下载目录分开。默认数据目录为 `%LOCALAPPDATA%\WeReadDesktop\`。

| 文件或目录 | 用途 |
|---|---|
| `exports\` | 默认下载目录，保存成品和续传断点 |
| `logs\` | 技术日志和本机下载完成记录 |
| `ui-prefs.json` | 下载目录、标注、译文等选项 |
| `history-imported.json` | 从 JSON 导入的记录 |
| `history-export.json` | 默认导出文件名，可在对话框中换成其他完整路径 |
| `weread-live-settings.lua` | API Key，按敏感文件保管 |
| `session-cookies.json` | 由 Windows DPAPI 保护的登录会话 |

## 快速开始

1. 打开下载工坊，点「扫码登录」按提示操作。已有凭证可以选「填写凭证」，详见[登录](#登录)。
2. 输入书名或作者，按 Enter 搜索。点击左侧条目，在右侧核对封面、作者、出版社和书籍 ID。
3. 在底部选择[标注方式](#标注方式)、[译文](#译文)和划线选项。点「立即下载」后，程序先检查第一章，成功后自动下载整本。**只想测试能否获取正文**时，点「先检查第一章」，检查完会停下。
4. 下载过程中可暂停，之后点「继续下载」。完成后点「打开下载目录」查看 EPUB。缺图和未能定位的划线会在完成提示和 `manifest.json` 中说明。

## 界面

| 页面 | 常用操作 |
|---|---|
| 下载工坊 | 搜索、查看详情、下载单书或[排队下载](#排队下载)。结果每页最多 6 本，列表和详情可分别滚动。 |
| 我的书架 | 浏览微信书架，打开、校验和管理本机导出。未登录时仍可管理本机文件。 |
| 下载记录 | 查看已完成的下载，导入或导出 JSON。 |
| 运行记录 | 查看本次运行最近 200 条进度。排查问题可在工坊打开「查看技术日志」。 |
| 存储占用 | 查看可识别的书籍、想法数据与断点占用，估算能回收的空间。 |
| 设置 | 更改下载目录，管理账号和导出选项，控制关闭按钮行为与下载完成后是否定位 EPUB，检查更新。 |

`Ctrl+F` 回到工坊并聚焦搜索框。`Ctrl+J` 打开队列。按 `F5` 后，当前页面用到的本机列表会在后台刷新，其他列表在下次查看时刷新。在已登录的书架页按 `F5` 还会刷新微信书架。弹窗打开时，这些快捷键暂停响应。

### 我的书架

![我的书架](docs/screenshots/02-shelf.png)

在「微信书架」点书名查看详情，点右侧下载按钮执行单书预检和下载。点「刷新书架」重新加载，读取失败时保留上次成功的列表。

「我的书架」和「存储占用」共用本机文件列表。读取成功后，30 秒内切换页面会复用结果，超过 30 秒再进入会在后台刷新。在资源管理器里移动或删除书籍后，可点「刷新本机」。下载期间，文件列表会等下载结束后再更新。刷新期间或读取失败时，仍可查看上次的结果，校验和清理暂不可用。

「本机已导出」按成品清单或断点状态中的书籍 ID 识别书籍。可以给成品目录改名，也可以在下载目录下多放一层分组。建议保持书籍目录内部的文件名和相对路径不变。

| 操作 | 效果 |
|---|---|
| 打开 | 在资源管理器中打开对应目录。 |
| 校验 EPUB | 离线检查成品，显示通过本数、失败项数和原因。 |
| 删想法 | 只删除 `reviews.jsonl` 中保存的原始数据。已嵌入 EPUB 的内容保留。 |
| 删除 | 确认后永久删除指定成品或断点及其受管理的附带文件。 |
| 清理断点 | 逐项列出可清理的断点。确认后删除所列断点，保留已完成的书。 |

**请为下载单独建一个目录。** 混有其他文件、正在下载、经过目录联接或无法确认归属时，程序会限制删除。清理前会再次检查文件和下载锁。旧版缺少内容摘要，无法识别所有同名替换。删除前请核对确认框中的目录名，尤其是自己改过的成品。

### 下载记录

下载记录来自本机完成日志和导入的记录，每页 50 条。切到其他页面再回来会保留页码。点「刷新记录」可重新读取本机记录。

点「导出记录」或「导入记录」，确认文件路径后再操作。导出 JSON 包含所有页面。导入时按记录去重，同一本书在不同时间完成的下载可以共存。导入后会回到第一页，并显示新增、重复和无效条数。即使没有 `logs\`，导入记录也可查看和再次导出。

记录仅说明曾经完成下载。导入记录不会复制书籍、登录凭证或断点，也不会把已删掉的书标为本机已下载。清理日志前可先导出记录。

### 设置

![设置](docs/screenshots/03-settings.png)

下载目录可更改或恢复默认。更改后会从新目录读取成品和断点，原文件留在原处。标注、译文和划线选择会自动保存。勾选「下载完成后在资源管理器中定位 EPUB」后，单书完成时定位成品，队列全部成功后只定位一次。Windows 下勾选「关闭窗口时最小化到托盘」（默认开启）后，点窗口关闭按钮或按 Alt+F4 会把窗口隐藏到通知区域，下载队列在后台继续运行；托盘图标左键显示或隐藏主窗口，右键打开菜单（显示主窗口、打开下载目录、退出）。取消勾选后，关闭窗口会直接退出程序。

---

## 标注方式

在工坊底部或「设置」里选择「标注」，决定 EPUB 保留哪些内容。

| 标注方式 | 划线 | 注释 | 想法 |
|---|---|---|---|
| **注释和想法**（默认） | 有 | 书末附录 | 书末附录 |
| **注释** | 有 | 书末附录 | 无 |
| **想法** | 有 | 无 | 书末附录 |
| **纯正文** | 无 | 无 | 无 |

**划线**默认勾选。「纯正文」不含划线，其余三种模式都可以单独关闭划线显示。

| 勾选 | 效果 |
|---|---|
| 勾选（默认） | 划线照常画进正文 |
| 取消 | 正文不再画划线高亮；注释与想法的收录、想法角标都不受影响 |

- 想法的数据挂在划线接口返回的区间上，所以取消勾选**不会**减少接口请求，只是不画标记；要连数据一起省掉，用「纯正文」档。
- 取消勾选的书，`manifest.json` 的 `omissions.underline_marks` 为 `false`，此时 `underlines_not_placed` 等划线计数为 0 表示**没有尝试落点**，不是「落点全部成功」。
- 换勾选会作废这本书的章节缓存并重取——划线在抓取时注入，与换标注方式同一代价。

**附录怎么排**：正文里只保留角标——注是橙色圆形「注」角标（内嵌位图，不挑字体），想法是蓝色 `[N]`——点角标跳到书末对应的条目，条目上的编号可以跳回原文。注按约 3000 条一册分批，想法单独一册，和普通章节一起出现在目录里，不占用阅读位置。

**各档的差别**：

- 「注释」不拉取想法数据；正文里原有的想法角标不会再指向附录。
- 「想法」只收想法；注释不导入正文，也不生成「注」角标。
- 「纯正文」连 `/book/underlines` 与 `/book/readreviews` 两个接口都不请求，每章少两个网络往返，是四种里最快、体积最小的。

工坊和设置页共用标注、译文和划线选项，切换书籍或重启程序时沿用上次的选择。每本书的断点会记录下载时使用的标注和划线设置。更改这两项后，如果旧章节与新设置不兼容，程序会重新获取正文。

---

## 译文

微信读书为部分外文书提供机器翻译。译文随章节正文一同下发：每段原文后紧跟一段中文（`class="wr-translation"`），并不是另一个接口或另一本书；章节标题的译文也是同一种元素（`<h1 class="wr-translation">`）。客户端靠样式表里的 `.wr-translation { display: none !important }` 隐藏译文、再用开关切换显示，这条规则原样带进 EPUB 会让译文存在于文件却不显示，因此导出时按档位处理。

在工坊底部或「设置」里用「译文」选择要保留的部分。

| 选项 | 结果 |
|---|---|
| **双语**（原文＋译文，默认） | 两部分都保留，段落交替；移除隐藏译文的样式规则 |
| **仅译文** | 只保留译文；每段译文紧邻的原文一并移除 |
| **仅原文** | 只保留原文；译文全部移除，含章节标题译文 |

- 只对带译文的书生效；中文书与未生成译本的书在三种档位下导出结果一致。
- 取舍发生在打包阶段：正文缓存始终保存完整双语内容，切换档位不需要重新下载。
- 译本不完整时（部分段落没有对应译文），「仅译文」会保留这些段落，不会丢弃。
- `manifest.json` 的 `omissions` 记录 `translation_mode`、`translation_paragraphs`、`chapters_with_translation`，可据此确认一本书是否带译文。

命令行等价：`WeReadWorker.exe <bookId> --translation bilingual|translation|original`。

译文为微信读书的机器翻译，质量参差；能否使用取决于账号对该书的翻译权限。程序只导出微信读书已生成的内容，不自行翻译，也不绕过权限限制。

---

## 排队下载

点书名查看详情。批量下载时，在搜索结果中勾选书籍，点「加入队列」，再点工坊底部的「队列」或按 `Ctrl+J`。按书名、作者和书籍 ID 核对顺序后，点「开始队列下载」。

> **只支持排队串行下载，不支持并发**：同一时间只下载一本书、一个章节请求。并发请求容易触发微信读书风控甚至封号，Worker 的 `--jobs` 只接受 `1`。

- 队列依次直接下载，自动首章预检只用于单书下载。
- 「暂停队列」保留当前进度，将未完成的当前书放回队首。暂停期间可以选另一本书点「下载单书」，结束后再点「继续队列」。
- 队列数量包含待下载、正在下载和本轮失败的书。队列未运行时可逐本移除待下载的书。修改搜索结果中的勾选不会改动已入队的书。
- 「清空队列」需要再次确认。按 `Esc` 可取消。确认后移除队列中的所有书，包括失败项，已下载的文件和断点都会保留。
- 队列结束后汇总结果。之前失败的书在暂停和继续后仍会列出，点「重试失败项」只处理未完成的书。已有章节符合当前设置时会继续使用。

---

## 导出结果

默认下载目录是 `%LOCALAPPDATA%\WeReadDesktop\exports\`。在「设置 → 下载目录 → 更改目录」切换位置后，程序会从新目录读取成品和断点。已有文件留在原处。

```
%LOCALAPPDATA%\WeReadDesktop\exports\
└── 书名-书籍ID\
    ├── 书名 - full.epub     # 成品，可直接阅读
    ├── manifest.json        # 章节清单 + 本书的缺失说明
    ├── reviews.jsonl        # 划线落点与想法原始数据
    └── bundle.json          # 上面几个文件的索引
```

- **EPUB** 包含正文、插图、目录和所选附录。封面优先取高清版本。
- **manifest.json** 记录章节顺序与 UID、`omissions`、附录清单和成品信息。新生成的清单还保存 EPUB 的 SHA-256。
- **reviews.jsonl**：每章的划线区间、选中文字、想法正文。删除它不影响已生成的 EPUB（「我的书架 → 删想法」做的就是这件事）。
- **bundle.json**：指向上述文件的相对路径，供工具读取。

`omissions` 里常见的字段：

| 字段 | 含义 |
|---|---|
| `text_complete` | 正文是否完整（缺章时不会发布 EPUB） |
| `underline_marks` | 正文里画没画划线（工坊或设置页的「划线」选项）；`false` 时划线相关计数为 0 表示没有尝试落点 |
| `images_dropped` / `chapters_with_dropped_images` | 服务端已删除或缺图的图片数与涉及章节 |
| `images_dropped_note_markers` | 其中属于「注」角标图（note.png）的数量；注文本身已保留 |
| `underlines_not_placed` / `chapters_with_unplaced_underlines` | 原文里找不到可用位置、被略去的划线条数与章节 |
| `unplaced_underline_details` | 上面这些划线的章节与区间（最多 200 条） |
| `translation_mode` / `translation_paragraphs` / `chapters_with_translation` | 按哪个译文档位导出的、正文里有多少段译文、涉及多少章（0 表示这本书没有译文） |

单张图片超过 64 MiB 时会跳过该图并计入缺失，不会让整章失败。

### 离线校验

在「我的书架」点「校验 EPUB」，或在安装目录的 PowerShell 中运行以下命令。将参数换成实际下载根目录。

```powershell
& .\WeReadWorker\WeReadWorker.exe --verify-exports "$env:LOCALAPPDATA\WeReadDesktop\exports"
```

校验覆盖 ZIP、XML、阅读顺序、章节目录、图片、锚点和附录往返链接。清单明确指向文件并记录了 SHA-256 时，还会比较内容摘要。第一层书籍目录支持未附清单的旧 EPUB，分组下的第二层只检查有效清单指定的文件。只读检查无需登录或外部插件。

`VERIFY_SUMMARY ok=3 fail=0` 表示 3 本通过。`ok=0 fail=0` 表示没有找到待校验的文件。出现失败时，`VERIFY_FAIL` 会列出原因，进程以非零状态退出。检查针对本程序生成的 EPUB，不能代替完整的 EPUB 标准验证。

---

## 登录

在工坊或设置页选择「扫码登录」，按提示扫码。如需验证码，输入后按 `Enter` 提交。程序会尝试取得 API Key 和登录会话。

也可以点「填写凭证」，填写自己的 API Key，按 `Enter` 转到 `wr_skey`，再按 `Enter` 保存。保存后点「检查登录状态」。按 `Esc` 可取消并清空尚未保存的输入。

「仅退出会话」保留 API Key，下载前需要重新登录。「彻底清除」同时删除本机 API Key 和会话。两项都不会删除书籍或断点。

## 数据与网络

- GUI 通过本机进程与 Worker 通信。Worker 访问微信读书服务，GUI 还会请求封面图片。已有完整凭证时，程序启动时会检查登录状态，之后约每 5 分钟复核一次，忙时推迟。
- 启动时会向 GitHub Releases 检查更新，也可在设置中手动检查。检查失败不影响本机校验。
- 凭证、下载记录、导出与日志保存在本机。反馈问题时仅提供经检查的必要日志片段，去掉账号、路径、书籍内容和凭证。不要发送整个数据目录。

---

## 常见问题

**下载卡在「正在预检…」或「正在下载…」**
Worker 启动、登录校验和断点扫描需要几秒；首次安装后系统扫描新程序可能更久。超过一分钟仍无进度时，打开「查看技术日志」查看 `logs\desktop-general.log` 以及对应书籍的 `logs\desktop-<书籍ID>.log` 里的 `FAILED`、`[THROTTLED]` 或 `[UNRESOLVED]` 记录。

**有些划线没有出现在书里**
微信读书给不出这条划线在原文里的位置时，程序会略去它而不是标错句子。数量与章节写在完成提示和 `manifest.json` 的 `omissions` 里。

**书里少了几张图**
微信读书服务端已删除的图片无法取回；超过 64 MiB 的单张图会被跳过。两种情况都计入 `omissions`，正文不受影响。

**队列里某本没完成**
队列结束后点「重试失败项」。也可以在微信书架点书名右侧的下载按钮，或回到工坊搜索该书继续下载。程序会复用与当前设置兼容的断点。

**重装后如何恢复记录**

下载目录仍在时，直接在设置中选回原目录。若已导出下载记录，在「下载记录」中导入 JSON。换机后请重新登录，Windows 保护的会话不宜复制到其他电脑。

**登录过期了怎么办**
状态灯显示「需要登录」时点账号按钮重新扫码，导出目录和断点不受影响。

---

## 已知限制

- 同一时间只有一个下载任务；队列是一本接一本串行执行。
- 切换标注方式会重新取章节正文（断点保留，但不沿用旧模式的缓存）。
- 划线定位依赖微信读书返回的字符区间；拿不到区间的划线会被略去。
- 译文是微信读书的机器翻译，质量参差；能不能取到取决于账号对这本书的翻译权限，程序不自己翻译、也不绕过权限。
- 古文注释里的「注」收集进附录，正文中保留「注」角标；个别书版的特殊排版元素可能无法原样还原。

---

## 关于 Kindle 插件适配

目前不考虑做微信读书的 Kindle 阅读器适配插件：做同类适配的开发者已经很多，重复投入意义不大。

本程序只负责把账号里的书导出成 EPUB，导出后可以自己放进 Kindle 或任意支持 EPUB 的阅读器。

---

## 开发与构建

| 路径 | 职责 |
|---|---|
| [src/rust-gui](src/rust-gui/) | `WeReadDesktop.exe`，eframe/egui 界面、任务队列、子进程通信、书架和下载记录 |
| [src/rust-worker](src/rust-worker/README.md) | `WeReadWorker.exe`，登录、数据请求、续传、打包和离线校验 |
| [src/rust-layout](src/rust-layout/) | 两端共享的目录布局、归属检查、文件权限和原子写入 |
| [src/rust-shared](src/rust-shared/) | GUI 与 Worker 共同使用的设置文件解析代码，两端分别编译和测试 |
| [src/weread](src/weread/) | 旧 Tk GUI 和 Python Worker 参考实现，供对照与测试使用 |
| [src/tools](src/tools/) | 版本同步、Rust 检查、原生组件打包和分发校验 |
| [tests](tests/) | Python 回归与打包检查。Rust 测试随各自模块维护。 |

### Windows 开发

用 x64 MSVC 开发终端运行 PowerShell，准备 Rust stable MSVC（检查脚本需要 Cargo 1.97 或以上）、rustfmt、Clippy、Visual Studio C++ Build Tools、Windows SDK 和带 Tk 的 Python。下面的命令从仓库根目录运行，Python 依赖安装在独立虚拟环境中。

```powershell
$env:CL = '/MD'
python -m venv .venv
$py = '.\.venv\Scripts\python.exe'
& $py -m pip install -r requirements-dev.txt
& $py src/tools/sync_version.py --check
& $py src/weread/privacy_gate.py --include-untracked
foreach ($part in 'worker', 'gui') {
    & $py src/tools/check_rust.py $part
    if ($LASTEXITCODE) { throw "Rust checks failed ($part)" }
}
$files = @(Get-ChildItem tests -Filter 'test_*.py' -File | Sort-Object Name | ForEach-Object FullName)
for ($i = 0; $i -lt $files.Count; $i += 12) {
    $end = [Math]::Min($i + 11, $files.Count - 1)
    $batch = $files[$i..$end]
    & $py -m pytest -q -rs -m 'not local_corpus' @batch
    if ($LASTEXITCODE) { throw "pytest failed" }
}
```

[CI](.github/workflows/ci.yml) 在 Windows 上用 Python 3.9 和 3.12 分批测试。依赖外部组件、本地样本或特定平台的测试可能跳过。

[Rust 检查脚本](src/tools/check_rust.py) 分别按 GUI 和 Worker 的 `Cargo.lock` 检查格式、运行 Clippy 和单元测试。共享库单独运行 Clippy，使用对应锁文件的临时副本。CI 并行执行 Rust 检查与 Release 构建，两端都通过后再汇总可执行文件，检查组件身份、版本、敏感信息和离线校验结果。

调试 GUI 时按安装布局放置两个程序，即同一父目录下的 `WeReadDesktop\WeReadDesktop.exe` 与 `WeReadWorker\WeReadWorker.exe`。Cargo 的 Worker 二进制名为 `weread-worker.exe`。用 `WEREAD_PRIVATE` 指向独立的测试目录，避免读写日常数据。完整下载还需要外部 Lua 插件。

### 制作安装包

先确认版本与第三方许可。变更版本时，编辑 `src/weread/version.py` 中的 `APP_VERSION`，再运行 `& $py src/tools/sync_version.py` 同步安装脚本及两个应用的清单和锁文件。

请将 `WEREAD_PLUGIN_DIR` 设为已核对来源、版本和分发许可的 `weread.koplugin` 目录。安装 Inno Setup 6 并使 `ISCC.exe` 可用。按以下顺序执行，每一步成功后再继续。

```powershell
& $py src/tools/sync_version.py --check
& $py src/tools/package_worker.py
& $py src/tools/package_gui.py
& $py src/tools/verify_bundle.py --installer-sources release-fresh
& $py src/tools/verify_no_credentials.py release-fresh
& $py src/tools/verify_native.py release-fresh
ISCC.exe packaging\installer\WeReadDesktop.iss
```

产物为 `release-installer\WeReadDownloader-Setup.exe`。CI 的原生组件检查不包含完整安装包。交付前还需在隔离环境中测试安装、升级、桌面操作与卸载。

### macOS 开发与运行

macOS 版本先支持 Apple Silicon（arm64），Intel 与 universal2 构建在后续版本处理。需要 macOS 12 或以上、Xcode Command Line Tools（提供 clang 及 `sips`、`iconutil`、`codesign`、`hdiutil`、`ditto`）、Rust stable（Cargo 1.97 或以上，含 rustfmt 与 Clippy）和 Python 3.9 或以上；不需要 Inno Setup、Visual Studio 或 PowerShell。首次使用先安装 Xcode Command Line Tools：

```bash
xcode-select --install
```

在仓库根目录运行下面的命令。外部 Lua 插件不随仓库分发，开发与打包前需要手动准备已核对来源、版本和分发许可的 `weread.koplugin` 目录，并用 `WEREAD_PLUGIN_DIR` 指定。调试时可用 `WEREAD_PRIVATE` 指向独立的测试目录，避免读写日常数据；设置后凭据改为保存在该目录的 0600 文件中，不读写系统钥匙串。

```bash
export WEREAD_PLUGIN_DIR=/path/to/weread.koplugin
python3 -m venv .venv
source .venv/bin/activate
python -m pip install -r requirements-dev.txt
python src/tools/sync_version.py --check
python src/tools/check_rust.py gui
python src/tools/check_rust.py worker
cargo test --manifest-path src/rust-layout/Cargo.toml
```

打包脚本调用 `cargo +stable build --release --locked` 构建 `WeReadDesktop` 与 `weread-worker`（应用内命名为 `WeReadWorker`），校验二进制为 arm64/通用 Mach-O 并校验插件目录，用 `sips` 和 `iconutil` 生成浅色与深色图标，组装 `release-macos/WeReadDownloader.app`。签名按从内到外的顺序：先用 ad-hoc 签 `Contents/MacOS/WeReadWorker`，再签整个应用 bundle，最后用 `codesign --verify --deep --strict --verbose=2` 验证。DMG 内包含应用本体与 `Applications` 快捷链接，最后连同 ZIP 一起打印 SHA-256。可用 `--skip-build` 复用已有 release 二进制，用 `--output-dir`、`--app-dir`、`--icons` 调整输出位置与图标源，用 `--gui-binary`、`--worker-binary` 在跳过构建时指定二进制。

```bash
python3 src/tools/package_macos.py
python3 src/tools/verify_macos.py release-macos/WeReadDownloader.app
open release-macos/WeReadDownloader.app
```

产物目录：

```
release-macos/
├── WeReadDownloader.app/
│   └── Contents/
│       ├── Info.plist
│       ├── MacOS/
│       │   ├── WeReadDesktop
│       │   └── WeReadWorker
│       └── Resources/
│           ├── AppIcon.icns
│           ├── AppIcon-Dark.icns
│           ├── icon.png
│           ├── icon-dark.png
│           ├── LICENSE
│           ├── THIRD_PARTY_LICENSES.txt
│           └── kindle_data/03_插件源码与解压文件/weread.koplugin/
├── WeReadDownloader-macOS-arm64.dmg
└── WeReadDownloader-macOS-arm64.zip
```

`Info.plist` 的 `CFBundleShortVersionString` 与 `CFBundleVersion` 由 `src/tools/sync_version.py` 和 `APP_VERSION` 同步；`sync_version.py --check` 同时检查 Inno Setup、两个 Cargo 清单和锁文件以及该文件。Bundle ID 为 `com.nianqianha.weread-downloader`。

`verify_macos.py` 离线检查 bundle 布局、Info.plist 版本与关键配置、二进制可执行权限、arm64 Mach-O 架构、插件与许可文件、icns/PNG 图标，并复用 `verify_no_credentials.py` 扫描凭据与敏感信息；在 macOS 上还会执行 `codesign --verify --deep --strict`，并运行两个二进制的 `--version` 核对版本。Worker 的导出离线校验与 Windows 一致：

```bash
release-macos/WeReadDownloader.app/Contents/MacOS/WeReadWorker --verify-exports /path/to/exports
```

签名采用 ad-hoc（`codesign --sign -`），未经 Apple Developer ID 签名和公证。下载或拷贝得到的 DMG 首次打开时，macOS 15 及以上不再提供右键「打开」绕过：请在访达中双击应用，按提示前往「系统设置 → 隐私与安全性」点击「仍要打开」；自己在本机构建的产物没有隔离属性，可直接打开。安装时把应用从 DMG 拖入「Applications」即可。

macOS 上的登录凭证由系统 Keychain 保存（Windows 使用 DPAPI）。为避免 GUI 与 Worker 两个 ad-hoc 可执行文件互相触发钥匙串授权弹窗，只有随包的 `WeReadWorker` 读写钥匙串，GUI 通过它的短命令查询状态和保存凭证；应用每次更新后签名哈希都会变化，首次读取旧钥匙串项时 macOS 可能要求确认访问，选择「始终允许」并输入登录密码即可。数据目录位于 `~/Library/Application Support/WeReadDesktop`，路径处理由 macOS 平台实现负责。

macOS 版本当前限制：仅提供 arm64 构建；仅 ad-hoc 签名且未公证，每次更新后首次读取钥匙串可能需要重新授权；检查更新后只提供「前往发布页」手动下载 macOS 安装包，不会下载或运行 Windows 安装程序；外部 Lua 插件不进入仓库，需手动放置并在打包时设置 `WEREAD_PLUGIN_DIR`。

---

## 许可证

本项目采用 [PolyForm Noncommercial 1.0.0](LICENSE)。个人可以按许可条款在**非商业**前提下使用、修改与再分发。商业用途需另行获得版权人书面授权。

项目于 2026 年 11 月 7 日从 MIT 切换到现行许可证，讨论和同意记录见 [#91](https://github.com/nianqianha/WeReadDownloader/issues/91)。源码标签 `v1.0.9` 中的 `LICENSE` 为 MIT，`v1.0.10` 至 `v1.0.13` 中已是 PolyForm Noncommercial 1.0.0。查阅旧版时，请核对该版本随附的许可文件。

第三方库的许可说明见 [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt)。外部 Lua 插件另附 `LICENSE` 和 `NOTICE`，分发前请单独核对。

---

## 免责声明

使用本程序前请完整阅读以下条款；继续使用即视为你已理解并接受全部内容。

1. **遵守服务条款**。使用本程序即表示你承诺遵守《微信读书用户服务协议》及腾讯的相关规则。本程序通过你自己的登录凭证访问微信读书接口，抓取导出的行为**可能超出微信读书允许的使用范围**；由此引发的账号功能受限、降权、**封禁**或其他任何处罚，风险由使用者自行承担，**作者与贡献者不承担任何责任**，也无法为你恢复账号。
2. **个人使用边界**。导出的内容（书、划线、注释和想法）版权归原作者与出版社所有。成品仅限你本人学习、研究使用；请勿传播、分享或转载。本程序按非商业许可证发布，商用需另行获得作者书面授权。
3. **按现状提供**。本程序不附带任何明示或默示的担保，包括但不限于可用性、准确性或不中断。因使用或无法使用本程序造成的任何直接或间接损失（含数据丢失、账号损失），作者与贡献者不承担责任。
4. **自担频率风险**。请使用你自己的账号登录；请求过密可能触发微信读书的访问频率限制或风控。
5. **随时停止**。若你不接受以上任何一条，请立即停止使用并删除本程序及全部导出内容。
6. **无隶属关系**。本项目为独立的开源工具，与腾讯、微信读书均无隶属、合作或授权关系。
7. **保留期限**。导出的成品请在 24 小时内删除；长期留存请自行购买正版。
8. **侵权处理**。版权方如认为本项目侵犯其权益，请通过 GitHub Issue 联系，将配合处理。
