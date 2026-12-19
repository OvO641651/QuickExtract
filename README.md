# 快速解压（QuickExtract）

Windows 桌面与本机网页归档工具，使用同一个 Rust 解压内核。可处理嵌套 ZIP/7z 和受支持的分卷，按压缩包或末级目录组织结果；桌面版另有批量队列、目录整理、密码库和系统托盘。默认保留原压缩包，不上传桌面文件。

## 下载与运行

从 [最新 Release](https://github.com/OvO641651/QuickExtract/releases/latest) 下载附件 `QuickExtract-<版本>.zip` **整包**；[历史版本](https://github.com/OvO641651/QuickExtract/releases)可在发布列表中找到。解压到普通、可写的独立目录。不要把页面的 **Code → Download ZIP** 当成可运行程序，它只包含源码。下载后可与 Release 中的 SHA-256 核对，再运行：

- `QuickExtract.exe`：桌面版，所有解压都在本机执行。
- `QuickExtract-Web.exe`：本机网页版，在浏览器中连接仅监听 `127.0.0.1` 的服务。它不是公网服务，上传内容在本机进程处理，不要直接向公网开放。

需要 Windows 及 Microsoft Edge WebView2 Runtime（桌面界面）；本机网页版另需要现代浏览器。便携版未签名，Windows 可能提示发布者未知，请核对下载来源和附件校验值。保持两个入口及 `runtime/` 目录在原位置，不要只复制 EXE。启动失败请确认目录权限、WebView2 是否安装，或在 [Issues](https://github.com/OvO641651/QuickExtract/issues) 中附上版本、复现步骤和脱敏错误信息；不要上传个人档案、密码或完整用户目录。

桌面版点击右上角关闭按钮时可选择隐藏到托盘或退出，并可记住选择；托盘不可用时不会隐藏无处恢复的窗口。任务进行中退出可等待完成或停止可取消任务并等待清理。网页启动器有自己的托盘，与桌面版互不影响。

## 主要功能

- 自动识别 ZIP、7z、部分 RAR 和受支持的原生/物理分卷；按层指定密码，Windows 下兼容严格可逆的 CP936 中文 ZIP 密码编码。未知或损坏的归档不会绕过密码验证。
- 输入和输出可在同一目录；默认不覆盖已有文件、不删除源文件。可选只保留媒体、创建 `解压结果` 文件夹、按末级目录分组或直接输出。
- 桌面版支持多目录串行队列、只读预览后的目录整理、独立的本机 DPAPI 密码库、受管缓存检查与历史标记清理。网页模式依浏览器授权范围读取文件，不读取本机任意绝对路径。
- 自带 7-Zip 运行组件供受支持格式使用；加密的原生分卷无法在不通过命令行泄露密码的情况下安全解压，会明确报告不支持。

## 从源码开发

Code 源码需要 Windows、Rust 工具链、Node.js、pnpm 和项目依赖，不是免安装发布包。安装依赖后，可在工作区执行 `pnpm run dev:desktop` / `pnpm run dev:web` 调试界面，或使用 `scripts/dev/Start-Desktop.bat` 与 `scripts/dev/Start-Web.bat` 启动完整调试应用。测试可先运行 `. ./scripts/Enter-BuildEnvironment.ps1`，再运行 `cargo test --offline`、`cargo test --offline --manifest-path apps/desktop/src-tauri/Cargo.toml`、`cargo test --offline --manifest-path services/api/Cargo.toml` 和 `node node_modules/typescript/bin/tsc --noEmit`。

构建、隔离验包、tag、发布附件与可选本地安装步骤见[维护者部署说明](docs/MAINTAINER-DEPLOYMENT.md)。公开前请阅读[第三方许可与分发说明](LICENSE-NOTICE.md)；该说明不是 QuickExtract 本体的开源许可证，仓库目前没有为本体授予独立的开源许可。[更新记录](CHANGELOG.md) 和 [多层压缩设计](docs/MULTILAYER-COMPRESSION.md) 提供进一步背景；[旧 Python 原型](legacy/python/README.md) 仅供历史参考，不作为现行运行入口。
