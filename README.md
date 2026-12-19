# 快速解压

桌面版与本地网页版共用 Rust 解压内核和 React 界面。0.7.5 的构建、隔离升级测试与跨端验收须按发布流程核对；便携包可按既有流程独立安装。源码、开发工具链、缓存和测试临时文件不随便携包发布；隔离验收不等于已更新实际部署。

## 直接运行

- 桌面版：在用户选定的部署目录（例如 `E:\QuickExtract`）运行根目录 `QuickExtract.exe`。
- 网页版（本机）：在同一部署目录运行根目录 `QuickExtract-Web.exe`；启动器管理自己的本地服务和托盘实例，可通过托盘菜单退出。需要 WebView2 或现代浏览器；服务只绑定 `127.0.0.1`，优先端口 `18787`，被占用则选择可用端口。
- 开发调试：只在源码工作区使用 `scripts/dev/Start-Desktop.bat` 和 `scripts/dev/Start-Web.bat`，它们编译 debug 版本再启动，不属于部署目录及便携 ZIP。首次使用需安装项目依赖。

桌面/网页 EXE 是本地构建的未签名程序。Windows 若显示“打开文件 - 安全警告 / 无法验证发布者”，这是 Windows 对未签名或带下载来源标记程序的安全策略，不是应用内弹窗。可先运行 `scripts/Unblock-Project.ps1`，或在文件属性中勾选“解除锁定”；若仍出现，需要在 Windows 中调整该目录的安全区域策略，或使用受信任的代码签名证书签名。**从源码构建的本地文件通常不会带下载标记。**

网页版目前只监听 `127.0.0.1`，是本地验收服务，没有登录、多用户隔离、公网 TLS 和限流，**不要直接暴露到公网**。

## 使用方式

桌面版选择输入/输出目录，输入统一密码，选择媒体类型和资源限制。默认只保留图片/视频、保留原压缩包、跳过同名文件、不删除源文件。输入与输出可以相同；同目录时自动建立 `解压结果`，避免把结果重新作为输入。输出按输入相对目录 + 每层归档原文件名组织，保留归档成员原文件名和后缀。可选“精简空的中间目录”（默认关闭）和覆盖同名文件；桌面版可勾选“完整解压成功后删除原始压缩包”，删除前要求分支没有跳过/筛选丢弃且源文件未改变。桌面端自动缓存优先选输出目录，再尝试输入目录和应用目录；也可手动选输出、输入、应用、系统或自定义目录。既有 `.work/t` 是旧版暂存位置，旧缓存须经过手动确认方可清理。输出目录诊断在工作进程身份下分步检测路径、写入、空间等，失败时查看具体步骤并重试或更换目录。

网页版支持两种本机处理方式：浏览器可在用户授权后逐个读取本地目录文件并提交处理，完成后按结果清单流式保存至另行授权的本地输出目录；网页目录整理同样通过浏览器文件系统授权先预览再执行，服务端不因选中目录而获得任意磁盘访问权限。传统选择文件或文件夹上传、处理后下载 ZIP 的方式继续兼容。使用前确认授权范围，浏览器不支持目录授权时改用上传/下载。桌面版另提供目录整理（智能整理、全部提升、仅清理空目录；预览后确认、冲突跳过或重命名、恢复上次整理）与独立窗口本机密码管理（默认明文表格展示、按备注或密码搜索、增删改、批量删除、复制；备注可留空，旧 DPAPI 加密库与原备注不变，按记录 ID 编辑）；密码只在桌面本机 UI 返回，持久化仍由 Windows DPAPI 加密，绝不打印在日志中。解压页面使用单一密码组合框选用或主动记住，验证成功后可询问保存；密码库不在网页版提供，也不会自动逐一尝试已存密码；整理与解压不能同时运行。桌面高级选项可设置自动、应用、输出或自定义临时目录，并可重新检测输出目录可用性。任务的“部分完成”“未发现压缩包”“全部跳过”等结果分开显示，仅在有实际输出且报告明确为 partial 时显示部分完成；零输出不提示下载或已保存，失败且零输出不显示 100%。解压与整理页面的主要操作按钮吸顶，滚动长列表时仍可使用。桌面与网页版分别提供适合各自授权/下载方式的使用指南。

0.7.3 起，桌面端提供缓存目录策略与磁盘空间预留检查，任务缓存按任务标识管理并在完成后清理；旧版缓存不会自动删除，须由用户查看并再次输入完整 ID 手动确认，未知内容或被占用的缓存保留不动。网页版仅使用服务端受管缓存，不向浏览器开放任意缓存目录。嵌入归档使用偏移读取，7z 解码按实际字节流所对应条目的路径处理，即使目录条目先于文件条目也不应将内容写到错误路径；这里不作性能提升承诺。新版解压选项支持按外到内分别编辑每层密码（可保留空层和密码首尾空格），并改进开关的视觉对齐。输入/输出目录可按界面分别配置；分卷候选目录只读参与匹配，不会因匹配自动删除外部目录中的卷。移动已有部署时，请先退出桌面与本机 Web、备份数据和密码库，确认新位置的普通权限可写性；不要直接移动低完整性标记的旧 EXE，也不要以更改系统 ACL 替代安装器的完整性校验。

## 0.7.5 便携布局与本地部署（Windows）

源码工作区为 `E:\QuickExtract\workspace`；0.7.5 便携 ZIP 可放在部署根目录下的 `E:\QuickExtract\packages\QuickExtract-0.7.5.zip`，但此处仅说明布局，不表示已复制到实际部署目录。ZIP 根就是可部署文件布局；可只读验包并在工作区临时目录隔离运行，不会写入部署目标：

```powershell
.\tests\portable-layout.ps1 -Package '<0.7.5 ZIP 路径>'
```

发布构建须经用户确认后执行 `scripts/Publish-Local.ps1`；它会在工作区内构建，并在部署根生成 ZIP 和更新程序，不是只读验证命令。已有便携清单和 `workspace` 的项目根若采用低完整性目录，必须**显式**传 `-ProjectRuntime` 才能原地更新 0.7.5 正式受管组件；脚本只对清单中校验过的发布文件设置并复核完整性标签：两个根入口在高完整性调用进程下标记 H、普通调用进程下标记 M（标签仅设运行上限，**不提权**）；worker、API、7-Zip 等其余受管文件标记 M。不递归修改项目根、`workspace`、`data`、未知文件或 DACL；只在 `.work` 下创建并清理本次事务备份，失败且无法完整回滚时保留备份供人工恢复。普通安装仍默认拒绝低完整性目标。仅打包工作区的现有 release 产物可调用 `scripts/New-PortablePackage.ps1`（默认输出在工作区 `release/packages`），需明确区分临时输出与正式发布位置。

本项目的主要部署方式是在 `E:\QuickExtract` 原地更新，桌面入口 `E:\QuickExtract\QuickExtract.exe` 与网页入口 `E:\QuickExtract\QuickExtract-Web.exe` 均保留在项目根。原地项目更新须先退出桌面和网页端、备份数据、独立隔离测试包，并在用户确认后运行 `scripts/Publish-Local.ps1 -ProjectRuntime`（仅当源码目录名为 `workspace` 时默认指向其父目录）；已有验证过的包也可通过 `scripts/Install-PortablePackage.ps1 -PackageDirectory '<解压目录>' -InstallDirectory 'E:\QuickExtract' -ProjectRuntime` 安装。不要直接复制或搬移带低完整性标记的旧 EXE，不要修改项目根 ACL 或提权；安装器拒绝低完整性进程及不安全链接，核对清单、运行双 worker 探针，失败时回滚受管文件，保留 data、workspace 和未知用户文件。

独立安装仅作为备选：将 ZIP 解压在与项目根无关的普通目录，用正常权限 PowerShell 运行 `scripts/Install-PortablePackage.ps1 -PackageDirectory '<解压目录>'`，默认目标为当前用户 `%LOCALAPPDATA%\QuickExtract\App`；也可指定 `-InstallDirectory '<独立目录>'`，可选 `-CreateShortcuts`。默认安装模式仍拒绝低完整性目标。安装前确认 ZIP 与程序、API 的版本一致。每次更新都应完成构建、隔离测试及验收后 `git push origin main`，并核验远端确有本次更新；若找不到仓库或无法核验，及时说明，不得声称已推送。GitHub Release 与本地便携包的管理流程分别处理。安装器可识别已校验的旧 0.6.1/0.6.2/0.6.3/0.7.0/0.7.1/0.7.2/0.7.3/0.7.4 清单；从旧版项目原地升级须显式使用 `-ProjectRuntime`，并先核对新旧包。多层压缩细节见 [多层压缩设计](docs/MULTILAYER-COMPRESSION.md)。

主要部署根目录为 `E:\QuickExtract`，源码工作区为其下的 `E:\QuickExtract\workspace`；桌面、网页双入口均在部署根。下图展示当前项目根布局；备选的独立用户安装目录不包含工作区和既有 packages：

```text
E:\QuickExtract\
├─ QuickExtract.exe
├─ QuickExtract-Web.exe
├─ portable-manifest.json       # 部署文件的 SHA-256 清单
├─ LICENSE-NOTICE.md
├─ 使用说明.txt
├─ runtime\
│  ├─ desktop\
│  │  ├─ quickextract-worker.exe
│  │  └─ 7zip\                  # 引擎及其许可证
│  └─ web\
│     ├─ quickextract-api.exe
│     ├─ quickextract-worker.exe
│     ├─ 7zip\                  # 引擎及其许可证
│     └─ web\                   # index.html 和引用的 JS/CSS
├─ data\web-instances\          # Web 日志、状态及实例元数据；运行时创建，不属于 ZIP
├─ .work\web\                   # Web 独立实例临时工作文件；运行时创建，不属于 ZIP
├─ .work\t\                     # 桌面版默认短路径临时区；运行时创建，不属于 ZIP
├─ workspace\                   # 源码与 scripts/dev，保留在部署根但不属于 ZIP
└─ packages\QuickExtract-0.7.5.zip  # 包本身，不位于 ZIP 内
```

白名单清单仅登记发布必需的程序、引擎与网页静态资源以及许可证说明，不包含任何运行时生成的数据。源码工作区内 `scripts/dev/Start-Desktop.bat`、`scripts/dev/Start-Web.bat`、`.build-tools/` 和构建缓存也不属于便携包；ZIP 不包含部署根的 `data/`、`.work/`、`workspace/`、`packages/`、密码库或用户文件。已有用户数据应保留在原位，不能通过清理发布文件间接删除。启动器只管理其自己启动的子进程，不清理其他实例或用户进程。

在本项目根执行原地部署，**须先由用户确认目标**，再运行 `scripts/Publish-Local.ps1 -ProjectRuntime`；源码目录名称恰为 `workspace` 时默认目标为其父目录 `E:\QuickExtract`，其他工作区不得使用项目原地模式。该脚本会写到工作区外，不是只读验包命令；先退出应用并备份数据，清单校验和隔离测试可先在工作区完成。

## 目录结构

```text
apps/desktop/        桌面端 Vite 入口；src-tauri 为 Tauri 窗口与任务桥接
apps/web/            网页端 Vite 入口
packages/ui/         桌面/网页共享 React 组件、协议、样式
crates/core/         Rust 解压核心
crates/worker/       独立工作进程（stdin/stdout JSON 协议）
services/api/        Axum 本机网页服务：上传、状态、取消、结果 ZIP
scripts/             构建环境、便携打包、手动本地部署；dev/ 仅工作区调试入口
tests/               真实样例验收脚本
docs/                用户提供的样例
design/              技术方案
legacy/python/       旧 Python 原型（仅供对照）
release/             工作区内构建中间产物；正式便携包在部署根 packages/
.build-tools/        项目内 Rust 工具链、Cargo/pnpm 缓存、临时文件
```

## 当前支持范围和限制

- **已实现并验证：ZIP（含 WinZip AES 加密 ZIP）、7z、RAR。** ZIP 使用 Rust 内置引擎；7z/RAR 使用随项目/发布目录附带的 7-Zip 26.06 引擎（`third_party/7zip`）。样本 `.zi删.png`、`.zi`、`.zi1`、`.zi删.mp4` 以及 210MB 的嵌套 7z 样例均已实测。
- 媒体按内容签名识别后筛选；输出保留原始文件名和后缀。普通 TXT 等非媒体说明文件在只保留图片/视频时会被跳过，不会当作压缩包继续递归。视频仅做常见容器签名判断，未验证视频轨。
- 支持可选“内层归档阈值（MB）”：默认 0 关闭；开启后，小于阈值的压缩包内层文件不再尝试继续解压，直接作为最终结果。顶层源归档不受阈值影响。
- 输入目录和输出目录现在可以相同或重叠；输入等于输出时自动写入 `解压结果` 子目录，生成的输出目录带 `.quickextract-result` 标记，后续扫描不会把结果再次当作输入。
- 压缩任务可按素材及线性层配置生成 ZIP/7z，并可对已完成的最外层归档按字节物理切分为 `名称.ext.001`、`.002`… 和 `名称.ext.qesplit.json`。这些不是 ZIP/7-Zip 原生分卷；带清单的分卷可在授权的输入目录中跨子目录匹配，重组前逐卷及整体进行 SHA-256 校验，单独 `.001` 不能绕过清单校验。多层解压密码按外层到内层逐层提供；当前 7z 压缩的口令安全通道尚未完成，不应宣称所有层均可安全设置 7z 密码。SHA-256 不是可抵御恶意替换的签名。多层设计与验收边界见 [多层压缩设计](docs/MULTILAYER-COMPRESSION.md)。
- RAR `part01/part02`、`rar/r00` 和 ZIP `z01/zip` 原生分卷与 `.qesplit.json` 物理分卷不同，识别和解包须基于完整文件组及受管缓存，不能将原生分卷按字节直接拼接；加密原生分卷无法安全通过命令行传密，返回 `VOLUME_UNSUPPORTED`。默认保留分卷；确认删除仅限输入范围内无重复、无共享、无跳过且完整成功的整组，同一磁盘的子目录可参与。0.7.5 支持按末级目录分组；新任务不在输出目录写结果标记或辅助索引，桌面私有索引仅排除未改动的生成归档，旧零字节结果标记可手动扫描、迁移、复核清理。本地 Web 只接受上传内容和相对路径，不接受浏览器提交的本机绝对路径，仍受 2 GiB 上传限额。
- 网页服务为内存任务表，重启后历史清空；启动清理旧临时目录，传统解压任务仍可打包结果 ZIP；上传上限 2 GiB、并发 4。浏览器下载能力与用户授权目录写入能力有别，不能保证多个分卷自动写入同一目录；大文件、断点续传与公网部署不应推定为已支持。未实现持久任务、多用户认证、病毒扫描、公网部署。
- 360 自动化引擎存在进程不退出、密码参数不可靠的问题；当前 7z/RAR 统一由随包 7-Zip 处理。

## 验收

```powershell
. .\scripts\Enter-BuildEnvironment.ps1
cargo test -p quickextract-core

$env:QUICKEXTRACT_SAMPLE_PASSWORD='<原 ZIP 样例密码>'
$env:QUICKEXTRACT_7Z_SAMPLE_PASSWORD='<7z 样例密码>'
python tests/verify_samples.py runtime/desktop/quickextract-worker.exe
python tests/verify_7z_sample.py runtime/desktop/quickextract-worker.exe
node tests/desktop-smoke.mjs release/QuickExtract/QuickExtract.exe
# 隔离验证 0.7.5 便携 ZIP；若 -Package 省略，按工作区位置寻找部署根 packages/
.\tests\portable-layout.ps1 -Package '<0.7.5 ZIP 路径>'
node tests/web-smoke.mjs
```

隔离升级测试另开**新的普通权限 PowerShell** 窗口，在源码工作区执行；不要先加载 `Enter-BuildEnvironment.ps1`（它会将 `TEMP` 指向工作区低完整性临时目录）。确认两个 ZIP 均存在，使用新窗口原有的 `$env:TEMP` 作为隔离测试根目录：

```powershell
.\tests\install-portable-safety.ps1 -Package '<0.7.5 ZIP 路径>' -PreviousPackage '<0.7.3 ZIP 路径>' -ScratchRoot $env:TEMP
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

- 调试源码：只在工作区执行 `scripts/dev/Start-Desktop.bat` 或 `scripts/dev/Start-Web.bat`，通过开发脚本执行 Vite 构建与 Rust debug 编译；不属于正式部署。首次使用需安装 pnpm 依赖（可先运行一次 `scripts/Build-Release.ps1`，或在工作区执行 `pnpm install`）。
- 发布打包：功能完成后在工作区执行 `scripts/Build-Release.ps1` 与 `scripts/New-PortablePackage.ps1`，使用 `tests/portable-layout.ps1` 验证 ZIP，再由用户决定是否运行 `scripts/Publish-Local.ps1` 更新部署根目录。
- `.gitignore` 排除 `target/`、`node_modules/`、`.build-tools/`、`.work/`、`.dsh-meow/`、`release/`、构建 EXE、运行 profile 和临时输出；不要提交 `.dsh-meow`（含本地会话/记忆数据）。
- 样例数据、密码和设计文档：样例位于 `docs/`，仅供本地验收，不修改也不提交 `docs/`；密码及桌面本机密码库不写入仓库，验收时用环境变量 `QUICKEXTRACT_SAMPLE_PASSWORD` 传入。
- 仓库尚未包含项目许可证，公开前需要确定许可证；第三方工具提示见 [LICENSE-NOTICE.md](LICENSE-NOTICE.md)。

## GitHub 仓库与备份

仓库地址：<https://github.com/OvO641651/uncompress_software>，主分支 `main`。

版本发布和仓库备份应由仓库负责人按其流程决定；本地开发可在工作区使用 `scripts/dev/*.bat`，正式发布前构建并验证便携 ZIP。不要提交 `docs/`、`.dsh-meow/`、`.build-tools/`、`node_modules/`、`target/`、`release/`、构建 EXE、运行 profile、日志或任何密码/私钥/令牌。发布物使用 GitHub Releases 或本地发布目录管理。

技术背景见 [v0.4 问题诊断与技术方案](design/问题诊断与技术方案-v0.4.md) 和 [v0.3 方案](design/快速解压软件技术方案-v0.3.md)。
