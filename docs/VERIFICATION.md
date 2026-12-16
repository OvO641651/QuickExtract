# 发布物验收记录

测试日期：2026-12-16。测试对象为 `release/` 中构建的最终可执行文件。样例包括 `docs/` 下两个压缩包，以及 `docs/新建文件夹/20261213-132553(1).7z`（约 210MB，因超过 GitHub 常规单文件限制不纳入 Git）；密码均通过环境变量传入，不写入仓库。

## 结果

| 验收 | 命令/对象 | 结果 |
|---|---|---|
| Rust 核心测试 | `cargo test -p quickextract-core` | 8 项通过：路径穿越、归档魔数识别、内容媒体识别、冲突跳过/覆盖、输入输出同路径/结果标记、内层阈值、内层失败保留源归档、成功删除源归档 |
| 原 ZIP 工作进程样例 | `tests/verify_samples.py release/QuickExtract/quickextract-worker.exe` | 成功；`source_count=2`、`archive_count=5`、3 个 GIF 内容文件、失败 0；源归档 SHA-256 前后不变 |
| 7z 工作进程样例 | `tests/verify_7z_sample.py release/QuickExtract/quickextract-worker.exe` | 成功；`source_count=1`、`archive_count=3`（7z → 7z → ZIP）、200 张图片、跳过 4 个 TXT、引擎 `rust-zip+7zip`；中文密码可解密 |
| 阈值与路径重叠 | 直接调用发布工作进程 | 阈值 300MB 时内层 7z 不再解压（输出 0）；输入=输出时实际写入 `解压结果`，首次 3 张图、第二次 0 张图且源文件保留 |
| 错误密码 | 直接调用发布工作进程 | 7z 错误密码约 0.08 秒快速失败，未挂起 |
| 桌面发布版 | `tests/desktop-smoke.mjs release/QuickExtract/QuickExtract.exe` | 通过 WebView 窗口填写输入/输出目录、密码并点击开始；3 张图路径与 SHA-256 校验通过 |
| 桌面发布版 7z | 本地临时桌面测试（同一 WebView 驱动，输入 `docs/新建文件夹`） | 通过 WebView 点击开始；输出 200 张 `.jpg`；随包 7-Zip 路径生效 |
| 本机网页版 | `tests/web-smoke.mjs`（使用 `release/Web`） | 跨域请求 403；同源 multipart 上传 2 个文件后任务成功；下载的 ZIP 中 3 个 `.jpg` 路径正确，归档节点数 5 |
| 本机网页版 7z | 本地临时 7z 上传脚本（`release/Web`） | 加密 7z 上传后任务成功；`source_count=1`、`archive_count=1`、`engine=rust-zip+7zip`；结果 ZIP 中 1 张图片 |

## 输出

```text
docs.zi删.png/12.zi/12.jpg
docs.zi删.png/123.zi删.mp4/123.jpg
123/1.zi1/1.zip.123/1.jpg
```

三份文件均为 2,716,701 字节，文件头 `GIF89a`，SHA-256 均为：

```text
1654ff55df06002b052e6cb95da5e7cbce8c0b51d02cb199424d9219465f3ca3
```

保留了归档成员原名与 `.jpg` 后缀；识别为图片是依据实际内容，不是扩展名。

7z 样例输出位于 `20261213-132553(1).7z/20261213-132553.7z/[Ryx] ...zip/` 下的 200 张 `.jpg`；4 个说明 TXT 在只保留图片的设置下被跳过。RAR 使用 7-Zip 引擎并用临时 RAR 文件验证，图片输出、TXT 跳过均通过。

## 未完成或未验证的边界

- 7z/RAR 由随包 7-Zip 26.06 引擎处理；如果用户删除 `7zip/7z.exe`，对应格式会明确报错，不能解压。
- 样例无真实视频；`.mp4` 成员实际是中间 ZIP，视频识别未验收。
- 7z 样例中的 200 张图片耗时约 2 秒（核心进程，本地磁盘）；Web/桌面全流程下的超大文件性能仍建议继续压测。
- Web 服务是仅绑定回环地址的本机验收服务，任务在内存中，无账号、持久化、断点续传、病毒扫描和公网部署；取消路径已实现但未做长时间运行压力测试。
- 测试中删除了桌面版运行产生的 WebView 临时 profile（`release/QuickExtract/runtime`），发布时不应携带该运行数据；首次启动会重新创建。
