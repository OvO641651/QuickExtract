# 使用与分发注意事项

本项目是用户本地运行的归档处理工具。项目在 `third_party/7zip/` 附带官方 7-Zip 26.06 命令行组件（`7z.exe`、`7z.dll` 及 `License.txt`、`readme.txt`），用于 7z/RAR 解压；其许可信息见该目录中的 `License.txt`（7-Zip 主要采用 GNU LGPL，部分代码采用 BSD 及 unRAR 许可限制）。360 压缩、WinRAR、Windows tar/libarchive 等本机工具不随项目分发；如需调用，应另行审核其许可、商标和再分发义务。

公共 Web 服务还应进行威胁建模、隐私和数据保留评审；不要把用户档案上传到未隔离的桌面环境处理。
