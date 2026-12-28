# 嵌套归档字节累计调查（2026-12）

## 范围与安全边界

- 基线：`main` `75b6a5c`（v0.7.6）。
- 只检查 `crates/core/src/lib.rs`、`crates/core/src/zip_window.rs` 及合成夹具；未读取、复制或修改用户样本，未涉及密码、RAR native 模块或桌面进程。
- 未降低任何 `Limits`：默认 `max_bytes` 仍为 10 GiB，`max_depth`、`max_entries` 语义未改。

## 已确认代码机制（不是用户样本根因结论）

1. `extract_zip_reader` 在每个 ZIP entry 的每个解码 chunk 上执行 `report.bytes += read`，并在超过 `req.limits.max_bytes` 时返回 `RESOURCE_LIMIT`。
2. `deliver_staged_files` 调 `process_extracted_file`；检测到 staged 文件是归档后，递归调用 `extract_archive(..., depth + 1, report, ...)`，继续使用同一个 `Report`。
3. 因而 `Report.bytes` 当前表示跨递归层的累计解码工作量：外层为内层 ZIP 文件写入 staging 的字节也会计入，随后内层 ZIP 解码其成员时再次计入。内层 ZIP 文件若不作为最终普通文件提交，其外层 staging 字节不是最终唯一输出，但仍受同一 `max_bytes` 计量。
4. 该设计同时是 ZIP 炸弹保护的一部分；本调查没有把累计检查改成最终输出计量，也没有放宽限制。
5. `detect_archive`/`zip_window::open` 会先读末尾最多 1 MiB；非 ZIP 情况还可能流式扫描头部最多 128 MiB。每个候选嵌套文件都可能重复付出此探测 I/O，是否值得优化需要真实阶段计时支持。

## 合成夹具（无敏感数据）

夹具在独立临时目录创建并在脚本结束时删除：

- 两个相邻 inner ZIP，每个含 8 MiB `GIF89a` 伪媒体 payload，使用 ZIP Stored；每个 inner ZIP 文件大小为 8,388,732 bytes。
- 一个 outer ZIP，含 `nested/inner-0.zip`、`nested/inner-1.zip` 和 1 MiB `media.gif`；outer 压缩文件大小为 80,733 bytes。
- Python 标准库脚本只用于生成/计时夹具，不代表 QuickExtract 核心执行结果。

按当前 `lib.rs` 账本可推导的字节：

| 项目 | bytes |
|---|---:|
| 外层 ZIP 解码到 staging（两个 inner ZIP + media） | 17,826,040 |
| 两个内层 ZIP 解码成员 | 16,777,216 |
| `report.bytes` 预期累计值 | **34,603,256** |
| 最终唯一普通文件输出（两个 payload + media） | 17,825,792 |

因此，若人为把 `max_bytes` 设在 17,825,792 与 34,603,256 之间，代码路径可能在内层递归时报告 `RESOURCE_LIMIT`，即使最终唯一输出总量尚未达到该阈值。这是静态机制推论，不是对用户第 1 项样本的复现，也不应被写成已确认错误。

## 核心测试状态

尝试执行：

```text
.build-tools\\cargo\\bin\\cargo.exe test -p quickextract-core nested_archives_accept_distinct_passwords_and_legacy_fallback -- --nocapture
.build-tools\\cargo\\bin\\cargo.exe test -p quickextract-core mixed_five_layers_and_twenty_zip_layers -- --nocapture
```

两次均在编译原生依赖阶段失败，未进入测试：MSVC `cl.exe` 报 `D8050`，无法执行 `c1.dll`（`bzip2-sys`、`zstd-sys`、`lzma-sys`）。尝试 `CARGO_BUILD_JOBS=1` 后仍相同。故本次没有声称 QuickExtract 集成测试通过，也没有声称得到用户样本错误码。

## 性能阶段基准（仅合成夹具）

数据位于 `E:\QuickExtract\workspace` 同一 E 盘独立临时目录；脚本创建后清理其全部内容。Python `zipfile` 的五轮测量（墙钟，ms）如下，机器/Disk 模式为当前 Windows 工作区的 E 盘同盘读写；未测跨盘，也未测 5.68 GB CFRP 真实文件：

| run | 扫描（尾 1 MiB + 头部） | 候选探测/目录读取 | ZIP 解码+暂存 | 提交复制 | 解码字节 |
|---:|---:|---:|---:|---:|---:|
| 1 | 0.355 | 0.848 | 11.361 | 10.700 | 17,826,040 |
| 2 | 0.394 | 0.164 | 10.481 | 8.326 | 17,826,040 |
| 3 | 0.382 | 0.165 | 11.296 | 8.235 | 17,826,040 |
| 4 | 0.420 | 0.176 | 9.767 | 9.144 | 17,826,040 |
| 5 | 0.331 | 0.154 | 10.672 | 8.414 | 17,826,040 |

合成测量显示解码+暂存与提交明显高于扫描/候选探测，但这是 Python 标准库、小型同盘夹具，不能外推 Rust 核心或大文件。没有足够证据支持对 `zip_window.rs` 做泛化优化；没有取消 checksum/认证/安全扫描，也没有修改核心逻辑。

## 待补证据与建议

1. 用户第 1 项仍缺少可核对的失败错误码、`Report.bytes`、限制值和最小可复现输入；在获得这些之前不要把累计计量推论定为根因。
2. 应在可工作的 Rust/MSVC 环境补充回归测试：外层 ZIP 含至少两个中型 inner ZIP 与普通文件，验证全部最终内容、`archive_count`、`RESOURCE_LIMIT` 边界，以及明确的 bytes 契约（累计解码工作量或最终唯一输出量只能选一种并在 API 文档中说明）。
3. 若产品决定保持“累计解码工作量”安全语义，建议仅补文档/回归断言；若改为最终唯一输出计量，必须另设独立的累计解码/展开上限，不能用去重后的输出字节替代 ZIP 炸弹防护。
4. 对 5.68 GB 真实样本，本次没有实际读取、解压、输出或跨盘性能数据；后续必须在用户明确授权且有足够临时空间时，于新临时目录分阶段计时并清理，仅报告实际测得结果。
