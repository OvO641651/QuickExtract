# 发布物验收记录

测试日期：2026-12-16。测试对象为 `release/` 中构建的最终可执行文件，样例为 `docs/` 下用户提供的两个压缩包；样例密码通过环境变量传入，不写入仓库。

## 结果

| 验收 | 命令/对象 | 结果 |
|---|---|---|
| Rust 核心测试 | `cargo test -p quickextract-core` | 6 项通过：路径穿越拦截、内容媒体识别、冲突跳过/覆盖、内层失败保留源归档、成功删除源归档、输出目录嵌套输入拒绝 |
| 工作进程真实样例 | `tests/verify_samples.py release/QuickExtract/quickextract-worker.exe` | 成功；`source_count=2`、`archive_count=5`、3 个 GIF 内容文件、失败 0；源归档 SHA-256 前后不变 |
| 桌面发布版 | `tests/desktop-smoke.mjs release/QuickExtract/QuickExtract.exe` | 通过 WebView 窗口填写输入/输出目录、密码并点击开始；3 张图路径与 SHA-256 校验通过 |
| 本机网页版 | `tests/web-smoke.mjs`（使用 `release/Web`） | 跨域请求 403；同源 multipart 上传 2 个文件后任务成功；下载的 ZIP 中 3 个 `.jpg` 路径正确，归档节点数 5 |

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

## 未完成或未验证的边界

- 当前内核只处理 ZIP（含 WinZip AES）；360、7-Zip、RAR、7z 外部引擎未集成。实测 `360zip.exe -X` 能写出未加密样本，但进程写完后不退出，且没有找到经过验证的无人值守密码参数；为可靠性，自动模式使用内置 ZIP/AES 引擎。界面不再提供 360/7-Zip 下拉选择。
- 样例无真实视频；`.mp4` 成员实际是中间 ZIP，视频识别未验收。
- Web 服务是仅绑定回环地址的本机验收服务，任务在内存中，无账号、持久化、断点续传、病毒扫描和公网部署；取消路径已实现但未做长时间运行压力测试。
- 测试中删除了桌面版运行产生的 WebView 临时 profile（`release/QuickExtract/runtime`），发布时不应携带该运行数据；首次启动会重新创建。
