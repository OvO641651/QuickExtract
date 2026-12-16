# 快速解压

桌面版与本地网页版共用 Rust 解压内核和 React 界面。发布物可直接运行，源码、工具链、缓存和临时文件均位于本目录。

## 直接运行

- 桌面版：双击本地构建的 `Start-Desktop.exe`，或直接打开 `release/QuickExtract/QuickExtract.exe`。这些 EXE 不纳入 Git，首次克隆后先运行 `scripts/Build-Release.ps1` 生成。
- 网页版（本机）：双击本地构建的 `Start-Web.exe`。它会启动本机服务、弹出服务窗口，并自动用默认浏览器打开页面；关闭该服务窗口即停止。系统需有 WebView2 或现代浏览器。若系统未自动弹出浏览器，可双击同目录的 [打开网页.url](打开网页.url)（默认地址 `http://127.0.0.1:18787`；若端口被占用，以控制台显示的地址为准）。
- 开发调试：保留 [Start-Desktop.bat](Start-Desktop.bat) 和 [Start-Web.bat](Start-Web.bat)。它们会编译当前源码的 debug 版本并启动（需要本机已完成依赖安装），改完代码后可直接用它调试，不必每次执行完整发布打包。发布打包只在需求完成时执行。

桌面/网页 EXE 是本地构建的未签名程序。Windows 若显示“打开文件 - 安全警告 / 无法验证发布者”，这是 Windows 对未签名或带下载来源标记程序的安全策略，不是应用内弹窗。可先运行 `scripts/Unblock-Project.ps1`，或在文件属性中勾选“解除锁定”；若仍出现，需要在 Windows 中调整该目录的安全区域策略，或使用受信任的代码签名证书签名。**从源码构建的本地文件通常不会带下载标记。**

网页版目前只监听 `127.0.0.1`，是本地验收服务，没有登录、多用户隔离、公网 TLS 和限流，**不要直接暴露到公网**。

## 使用方式

桌面版选择输入/输出目录，输入统一密码，选择媒体类型和资源限制。默认只保留图片/视频、保留原压缩包、跳过同名文件、不删除源文件。输入与输出可以相同；同目录时自动建立 `解压结果`，避免把结果重新作为输入。输出按输入相对目录 + 每层归档原文件名组织，保留归档成员原文件名和后缀。可选“精简空的中间目录”（默认关闭）和覆盖同名文件；桌面版可勾选“完整解压成功后删除原始压缩包”，删除前要求分支没有跳过/筛选丢弃且源文件未改变。默认自动暂存改用项目内短路径 `.work/t`（已忽略 Git），避免长路径嵌套导致的创建失败；“输出目录”与“自定义目录”暂存策略仍可选。输出目录诊断在工作进程身份下分步检测路径、写入、空间等，失败时查看具体步骤并重试或更换目录。

网页版支持两种本机处理方式：浏览器可在用户授权后逐个读取本地目录文件并提交处理，完成后按结果清单流式保存至另行授权的本地输出目录；网页目录整理同样通过浏览器文件系统授权先预览再执行，服务端不因选中目录而获得任意磁盘访问权限。传统选择文件或文件夹上传、处理后下载 ZIP 的方式继续兼容。使用前确认授权范围，浏览器不支持目录授权时改用上传/下载。桌面版另提供目录整理（智能整理、全部提升、仅清理空目录；预览后确认、冲突跳过或重命名、恢复上次整理）与独立窗口本机密码管理（默认明文表格展示、按备注或密码搜索、增删改、批量删除、复制；备注可留空，旧 DPAPI 加密库与原备注不变，按记录 ID 编辑）；密码只在桌面本机 UI 返回，持久化仍由 Windows DPAPI 加密，绝不打印在日志中。解压页面使用单一密码组合框选用或主动记住，验证成功后可询问保存；密码库不在网页版提供，也不会自动逐一尝试已存密码；整理与解压不能同时运行。桌面高级选项可设置自动、应用、输出或自定义临时目录，并可重新检测输出目录可用性。任务的“部分完成”“未发现压缩包”“全部跳过”等结果分开显示，仅在有实际输出且报告明确为 partial 时显示部分完成；零输出不提示下载或已保存，失败且零输出不显示 100%。解压与整理页面的主要操作按钮吸顶，滚动长列表时仍可使用。桌面与网页版分别提供适合各自授权/下载方式的使用指南。

## 0.6.1 便携包与用户自主安装（Windows）

先在项目内完成正式发布构建，再由用户手动运行生成脚本；不会自动安装：

```powershell
.\scripts\Build-Release.ps1
.\scripts\New-PortablePackage.ps1
# 生成 release\packages\QuickExtract-0.6.1.zip；可用 -OutputDirectory 指定项目内其他目录
```

生成脚本只把桌面与网页正式 EXE、网页入口及入口引用的 JS/CSS、7-Zip 引擎和其许可证说明、`LICENSE-NOTICE.md` 纳入白名单并写入 SHA-256 清单；不复制 `runtime/`、`.qe/`、`.quickextract-data/`、`.work/`、用户资料、密码库或构建缓存。请先退出桌面程序和网页启动器，然后由用户选择固定目录，手动解压并安装：

```powershell
Expand-Archive -LiteralPath '.\release\packages\QuickExtract-0.6.1.zip' -DestinationPath '.\release\packages\QuickExtract-0.6.1' -ErrorAction Stop
.\scripts\Install-PortablePackage.ps1 -PackageDirectory '.\release\packages\QuickExtract-0.6.1' -InstallDirectory 'E:\QuickExtract'
# 也可由用户自行改选其他已存在父目录下的固定路径
```

安装工具先验证清单和所有文件哈希，并将待部署文件暂存于目标目录同盘；仅更新已登记的正式文件，拒绝覆盖现有用户内容。部署过程中若文件被占用或写入失败，会尝试回滚已更换的正式文件，若回滚异常则保留 `.qe-update-*` 备份并报告路径供人工恢复。原有 `.quickextract-data/passwords.dat`（Windows DPAPI 密码库）及任何 `runtime/`、`.qe/` 用户数据不被打包、搬移或覆盖；旧目录中的密码库不会自动转移到新目录。如果要沿用原密码库，请自行确认原目录及账户的备份与迁移方式，勿让新安装脚本处理真实数据。工具不自动提权、不修改 Windows 安全策略或进程完整性，也不会自行向项目外的目录安装；示例安装命令须由用户在本机主动运行。

## 目录结构

```text
apps/desktop/        桌面端 Vite 入口；src-tauri 为 Tauri 窗口与任务桥接
apps/web/            网页端 Vite 入口
packages/ui/         桌面/网页共享 React 组件、协议、样式
crates/core/         Rust 解压核心
crates/worker/       独立工作进程（stdin/stdout JSON 协议）
services/api/        Axum 本机网页服务：上传、状态、取消、结果 ZIP
scripts/             构建环境、发布构建、网页启动
tests/               真实样例验收脚本
docs/                用户提供的样例
design/              技术方案
legacy/python/       旧 Python 原型（仅供对照）
release/             可直接运行的发布物
.build-tools/        项目内 Rust 工具链、Cargo/pnpm 缓存、临时文件
```

## 当前支持范围和限制

- **已实现并验证：ZIP（含 WinZip AES 加密 ZIP）、7z、RAR。** ZIP 使用 Rust 内置引擎；7z/RAR 使用随项目/发布目录附带的 7-Zip 26.06 引擎（`third_party/7zip`）。样本 `.zi删.png`、`.zi`、`.zi1`、`.zi删.mp4` 以及 210MB 的嵌套 7z 样例均已实测。
- 媒体按内容签名识别后筛选；输出保留原始文件名和后缀。普通 TXT 等非媒体说明文件在只保留图片/视频时会被跳过，不会当作压缩包继续递归。视频仅做常见容器签名判断，未验证视频轨。
- 支持可选“内层归档阈值（MB）”：默认 0 关闭；开启后，小于阈值的压缩包内层文件不再尝试继续解压，直接作为最终结果。顶层源归档不受阈值影响。
- 输入目录和输出目录现在可以相同或重叠；输入等于输出时自动写入 `解压结果` 子目录，生成的输出目录带 `.quickextract-result` 标记，后续扫描不会把结果再次当作输入。
- 网页服务为内存任务表，重启后历史清空；启动清理旧临时目录，成功任务打包结果 ZIP 后删除输入和中间输出；上传上限 2 GiB、并发 4。未实现持久任务、断点续传、多用户认证、病毒扫描、公网部署。
- 360 自动化引擎存在进程不退出、密码参数不可靠的问题；当前 7z/RAR 统一由随包 7-Zip 处理。

## 验收

```powershell
. .\scripts\Enter-BuildEnvironment.ps1
cargo test -p quickextract-core

$env:QUICKEXTRACT_SAMPLE_PASSWORD='<原 ZIP 样例密码>'
$env:QUICKEXTRACT_7Z_SAMPLE_PASSWORD='<7z 样例密码>'
python tests/verify_samples.py release/QuickExtract/quickextract-worker.exe
python tests/verify_7z_sample.py release/QuickExtract/quickextract-worker.exe
node tests/desktop-smoke.mjs release/QuickExtract/QuickExtract.exe
node tests/web-smoke.mjs
```

已实测：2 个源归档、5 个 ZIP 节点，输出 `1.jpg`、`12.jpg`、`123.jpg`，失败 0；三张图均为 2,716,701 字节 GIF，SHA-256 同为 `1654ff55df06002b052e6cb95da5e7cbce8c0b51d02cb199424d9219465f3ca3`。输出路径为：

```text
docs.zi删.png/12.zi/12.jpg
docs.zi删.png/123.zi删.mp4/123.jpg
123/1.zi1/1.zip.123/1.jpg
```

桌面 EXE 通过 `desktop-smoke.mjs` 真实启动 WebView、填写路径与密码并点击开始；网页服务通过 `web-smoke.mjs` 上传、轮询并下载结果 ZIP。Rust 核心测试覆盖路径穿越、归档魔数识别、内容媒体识别、冲突跳过/覆盖、输入输出路径重叠、内层阈值、内层失败不删除源归档。

7z 样例（本地 `docs/新建文件夹/20261213-132553(1).7z`，不纳入 Git）实测：1 个源 7z → 内层 7z → ZIP，共 3 个归档节点，输出 200 张图片，跳过 4 个说明 TXT，引擎 `rust-zip+7zip`；核心解压耗时约 2 秒。样例中没有真实视频，`.mp4` 成员本身是中间 ZIP。

## 构建

```powershell
. .\scripts\Build-Release.ps1
```

`Enter-BuildEnvironment.ps1` 把 `CARGO_HOME`、`RUSTUP_HOME`、`TEMP/TMP`、npm 缓存和 Cargo target 指向项目内 `.build-tools/` 与 `target/`，并初始化 MSVC 环境。使用的外部组件是机器预装的 Visual Studio 2017（`D:\VS2017`）、Windows SDK、WebView2、Node.js 和浏览器，没有复制进项目；此前 rustup 写入用户目录 `.cargo\bin` 被拒绝，后改为项目内安装。

## 开发调试与仓库

- 调试源码：`Start-Desktop.bat` / `Start-Web.bat` 调用 `scripts/Start-Desktop-Dev.ps1` / `scripts/Start-Web-Dev.ps1`，执行 Vite 构建和 Rust debug 编译，不生成发布包。首次使用前需已安装 pnpm 依赖（可先运行一次 `scripts/Build-Release.ps1`，或在项目根目录执行 `pnpm install`）。
- 发布打包：功能完成后执行 `scripts/Build-Release.ps1`，生成 `release/` 和根目录 EXE。
- `.gitignore` 已排除 `target/`、`node_modules/`、`.build-tools/`、`.work/`、`.dsh-meow/`、`release/`、根目录 EXE、运行 profile 和临时输出；不要提交 `.dsh-meow`（含本地会话/记忆数据）。
- 样例数据、密码和设计文档：样例位于 `docs/`，仅供本地验收，不修改也不提交 `docs/`；密码及桌面本机密码库不写入仓库，验收时用环境变量 `QUICKEXTRACT_SAMPLE_PASSWORD` 传入。
- 仓库尚未包含项目许可证，公开前需要确定许可证；第三方工具提示见 [LICENSE-NOTICE.md](LICENSE-NOTICE.md)。

## GitHub 仓库与备份

仓库地址：<https://github.com/OvO641651/uncompress_software>，主分支 `main`。

以后每次完成代码、文档或功能更新，都要提交并推送到该仓库备份；调试阶段可用 `.bat` 做 debug 构建，需求完成后再执行 `scripts/Build-Release.ps1` 并提交。不要提交 `docs/`、`.dsh-meow/`、`.build-tools/`、`node_modules/`、`target/`、`release/`、根目录 EXE、运行 profile、日志或任何密码/私钥/令牌。发布物使用 GitHub Releases 或本地发布目录管理。

技术背景见 [v0.4 问题诊断与技术方案](design/问题诊断与技术方案-v0.4.md) 和 [v0.3 方案](design/快速解压软件技术方案-v0.3.md)。
