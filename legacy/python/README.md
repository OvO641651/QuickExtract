# 快速解压（Windows 桌面版）

一个用于批量处理异常扩展名和多层嵌套压缩包的 Windows 小工具。界面使用 Python 内置 Tkinter，不需要额外 Python GUI 包。

## 已实现

- 选择输入/输出文件夹、统一密码、最终内容类型（图片/视频/全部文件）。
- 按文件头识别 ZIP/7z/RAR 与 GIF/PNG/JPEG/WebP/MP4 等媒体，不依赖扩展名判断。
- 递归解压每个归档分支，保留输入相对路径和归档内部相对目录；不按内容哈希合并不同来源。
- ZIP 使用 Python 标准库；WinZip AES 加密 ZIP 优先尝试 Windows `tar.exe`（bsdtar/libarchive）并传入密码；其他格式可选已安装的 360/7-Zip/WinRAR。
- 输出默认跳过已存在文件，可在界面切换为覆盖；保留归档成员原名/扩展名。
- 处理成功后删除中间临时工作目录；可勾选删除成功解出的原始输入压缩包（不可恢复，失败的输入包保留）。
- 最大递归层数、文件数、单归档/总展开体积、任务超时及非目标文件保留均可设置。
- 日志、配置位置：`%APPDATA%\QuickExtract\`。

## 运行

需 Windows 10/11 和 Python 3.10+。运行源码即可启动完整界面。当前环境未安装 PyInstaller，因此尚未生成打包后的独立 `.exe`；需要发布时可先执行 `python -m pip install -r requirements-build.txt`，再运行 `build_windows.bat`。360 压缩不随项目捆绑，目标电脑需自行安装。

```powershell
cd E:\uncompress_software
python .\quickextract.py
```

若已安装 360 压缩，初始自动检测并优先选用。当前版本用 360 文档/实测常见的 `360zip.exe -X <archive> <dest>` 参数，不假定 360 的密码参数兼容；密码保护归档若 360 调用失败，可在“高级设置”选 `7z` 或 `winrar`。标准库 ZIP（含 AES 的样例）尝试 `tar.exe --passphrase` 后端。Windows 内置 tar 在不同 Windows 版本的 libarchive 能力不同，因此加密兼容性要在目标电脑实测。

## 测试

```powershell
python -m unittest -v
python .\quickextract.py --self-test
```

工作目录 `docs/` 的实测内容：`docs.zi删.png` 是 WinZip AES-256 外层 ZIP，内部含两个 ZIP，再分别得到一个 GIF；`docs/123/1.zi1` 是未加密 ZIP，内部再含 ZIP，最后得到 GIF。样例密码由用户提供。当前样例没有真实视频；内部扩展名为 `.mp4` 的成员实际是 ZIP。测试时先不要勾选“删除原始压缩包”。

## 当前限制/验收前注意

- 此交付是桌面版源码 MVP，**不是**公共 Web 服务，也尚未生成独立 `.exe`。面向公众的 Web 服务需要独立设计账号/配额/上传存储/异步任务队列、容器隔离、资源限制、TLS、恶意归档防护、过期清理和隐私政策；不得将这个桌面程序直接暴露到公网。
- 360zip 参数、密码支持及命令行进程参数可见性取决于具体版本。密码不写入日志，但调用外部程序时密码可能出现在本机进程参数中；敏感场景优先采用有安全密码输入通道的引擎。
- TAR 对加密 ZIP 的安全解包需要在实际目标 Windows 版本测试；存在不支持/错误密码时会记录失败，不删除输入原件。
- 输入目录中本来就存在的普通媒体只作为扫描内容，不重复复制到输出；从压缩包中解出的媒体会按归档分支输出，保留归档成员名称和原扩展名。
- 软件不会自动修正原文件扩展名；按真实签名判断该文件属于所选类型，但按用户确认保留解压后的文件名和后缀。
- 仅对常见媒体签名做判断，容器签名不等于视频轨检测；高可靠视频分类后续应增加 ffprobe/媒体库。

## 项目文件

- `quickextract.py`：应用及核心归档流水线
- `test_quickextract.py`：可重复的自动化单元/集成测试
- `README.md`：运行和验收说明
