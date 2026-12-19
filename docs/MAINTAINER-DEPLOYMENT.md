# 维护者：本地构建与部署

此文档适用于仓库维护者。路径示例不是软件运行要求，也不是已部署声明。公开下载请参见仓库首页的 Releases。

## 发布前核验

在 Windows 上安装 Rust、Node.js、pnpm 和 WebView2 Runtime。项目提供隔离的构建环境入口，首先执行：

```powershell
. ./scripts/Enter-BuildEnvironment.ps1
cargo test --offline
cargo test --offline --manifest-path apps/desktop/src-tauri/Cargo.toml
cargo test --offline --manifest-path services/api/Cargo.toml
node node_modules/typescript/bin/tsc --noEmit
./scripts/Build-Release.ps1
./scripts/New-PortablePackage.ps1
./tests/portable-layout.ps1 -Package 'release/packages/QuickExtract-0.7.6.zip'
./tests/install-portable-safety.ps1 -PreviousPackage '<0.7.5 ZIP 路径>' -Package 'release/packages/QuickExtract-0.7.6.zip' -ScratchRoot $env:TEMP
```

构建与隔离验收不等于实际部署。`Build-Release.ps1` 写入工作区 `release/`；`New-PortablePackage.ps1` 只从明确允许的文件创建 ZIP。0.7.6 清单应当在 ZIP 根目录，旁边是 `QuickExtract.exe` 和 `QuickExtract-Web.exe`，其余运行组件位于 `runtime/`。不得把源码、测试数据、密码库、个人文件、构建缓存加入 ZIP。核对清单 SHA-256，确认 API 健康检查与桌面运行后，记录 ZIP 自身的 SHA-256：

```powershell
Get-FileHash 'release/packages/QuickExtract-0.7.6.zip' -Algorithm SHA256
```

在代码提交、推送和远端核验完成后，由维护者建立 `v0.7.6` tag 与对应 GitHub Release，上传经过隔离验收的整包 ZIP 和 SHA-256 校验值。没有上传附件前，首页不应声称 Release 已可下载。公开分发前核对 [第三方许可说明](../LICENSE-NOTICE.md) 并完成依赖许可证审查；本仓库没有声明 QuickExtract 本体的许可证。

## 现有本地项目原地升级

项目部署根目录示例为 `E:\QuickExtract`，源码工作区示例为 `E:\QuickExtract\workspace`。不属于公开便携包布局。先退出桌面和 Web、备份用户数据与密码库，再确认目标是受管安装且可回滚。只有用户明确授权才运行 `scripts/Publish-Local.ps1 -ProjectRuntime`；它会构建并写入部署目录。独立普通目录安装使用 `scripts/Install-PortablePackage.ps1 -PackageDirectory '<解压目录>'`，默认目标为 `%LOCALAPPDATA%\QuickExtract\App`。升级不递归改 ACL，不复制低完整性 EXE，不触碰 `workspace`、`data`、未知文件。旧清单 0.6.1–0.6.3 和 0.7.0–0.7.5 可经严格校验后升级；每次要在隔离副本先测试。

仅用于开发的调试入口是 `scripts/dev/Start-Desktop.bat` 与 `scripts/dev/Start-Web.bat`。本地 Web 仅监听 `127.0.0.1`，无公网登录、隔离、TLS 或限流，绝不能直接对公网提供服务。
