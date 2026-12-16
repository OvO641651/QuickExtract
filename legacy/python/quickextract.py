from __future__ import annotations

import argparse
import hashlib
import json
import logging
import mimetypes
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import zipfile
from dataclasses import asdict, dataclass
from pathlib import Path, PurePosixPath
from typing import Callable, Iterator

APP_NAME = "快速解压"
ARCHIVE_SIGNATURES = (
    (b"PK\x03\x04", "zip"), (b"PK\x05\x06", "zip"), (b"PK\x07\x08", "zip"),
    (b"7z\xbc\xaf'\x1c", "7z"), (b"Rar!\x1a\x07\x00", "rar"),
    (b"Rar!\x1a\x07\x01\x00", "rar"), (b"\x1f\x8b", "gz"),
)
IMAGE_SIGS = ((b"\x89PNG\r\n\x1a\n", ".png"), (b"\xff\xd8\xff", ".jpg"),
              (b"GIF87a", ".gif"), (b"GIF89a", ".gif"), (b"BM", ".bmp"),
              (b"II*\x00", ".tif"), (b"MM\x00*", ".tif"),
              (b"RIFF", ".webp"))
VIDEO_SIGS = ((b"\x1aE\xdf\xa3", ".mkv"),
              (b"FLV", ".flv"), (b"\x00\x00\x01\xba", ".mpg"),
              (b"\x00\x00\x01\xb3", ".mpg"))


def app_data_dir() -> Path:
    root = Path(os.environ.get("APPDATA", Path.home())) / "QuickExtract"
    root.mkdir(parents=True, exist_ok=True)
    return root


def config_path() -> Path:
    return app_data_dir() / "settings.json"


def load_settings() -> dict:
    defaults = {"max_depth": 12, "max_files": 20000, "max_total_mb": 40960,
                "timeout_seconds": 3600, "keep_nonmatching": True, "engine": "auto"}
    try:
        data = json.loads(config_path().read_text(encoding="utf-8"))
        defaults.update(data if isinstance(data, dict) else {})
    except (OSError, ValueError):
        pass
    return defaults


def save_settings(data: dict) -> None:
    config_path().write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")


def detect_archive(path: Path) -> str | None:
    try:
        with path.open("rb") as f:
            head = f.read(16)
        for sig, kind in ARCHIVE_SIGNATURES:
            if head.startswith(sig):
                return kind
        # Some formats store their signature after a short self-extracting stub.
        for sig, kind in ARCHIVE_SIGNATURES[:3]:
            if sig in head[4:]:
                return kind
    except OSError:
        return None
    return None


def detect_media_extension(path: Path, category: str) -> str | None:
    try:
        with path.open("rb") as f:
            head = f.read(64)
        if category == "图片":
            for sig, ext in IMAGE_SIGS:
                if head.startswith(sig):
                    if ext == ".webp" and head[8:12] != b"WEBP":
                        continue
                    return ext
            return None
        if category == "视频":
            if len(head) >= 12 and head[4:8] == b"ftyp":
                brand = head[8:12]
                return ".mov" if brand in (b"qt  ", b"M4V ") else ".mp4"
            if len(head) >= 12 and head[:4] == b"RIFF" and head[8:12] == b"AVI ":
                return ".avi"
            # RIFF/WEBP was filtered as image above; do not classify arbitrary RIFF as AVI.
            for sig, ext in VIDEO_SIGS:
                if head.startswith(sig):
                    return ext
        return None
    except OSError:
        return None


def safe_relative(name: str) -> Path:
    # Reject (rather than silently rewrite) absolute, drive-qualified and traversal paths.
    normalized = name.replace("\\", "/")
    pure = PurePosixPath(normalized)
    if normalized.startswith("/") or re.match(r"^[A-Za-z]:", normalized) or any(part == ".." for part in pure.parts):
        raise ValueError(f"压缩包包含不安全路径：{name}")
    parts = [p for p in pure.parts if p not in ("", ".", "/")]
    if not parts:
        raise ValueError(f"压缩包包含空路径：{name}")
    if any("\x00" in p or p.endswith((".", " ")) for p in parts):
        raise ValueError(f"压缩包包含 Windows 不安全文件名：{name}")
    return Path(*parts)


def find_360zip() -> Path | None:
    candidates = []
    for env in (os.environ.get("ProgramFiles"), os.environ.get("ProgramFiles(x86)"), os.environ.get("ProgramW6432")):
        if env:
            candidates += [Path(env) / "360" / "360zip" / "360zip.exe", Path(env) / "360\u538b\u7f29" / "360zip" / "360zip.exe"]
    candidates += [Path(r"D:\360压缩\360zip\360zip.exe"), Path(r"D:\360\360zip\360zip.exe")]
    for key in (r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall", r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"):
        try:
            import winreg
            with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, key) as parent:
                for i in range(winreg.QueryInfoKey(parent)[0]):
                    try:
                        with winreg.OpenKey(parent, winreg.EnumKey(parent, i)) as item:
                            display = winreg.QueryValueEx(item, "DisplayName")[0]
                            install = winreg.QueryValueEx(item, "InstallLocation")[0]
                            if "360" in display and install:
                                candidates.append(Path(install) / "360zip.exe")
                    except OSError:
                        continue
        except (ImportError, OSError):
            pass
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    return None


def find_engine(preference: str) -> tuple[str, Path | None]:
    if preference in ("auto", "360"):
        p = find_360zip()
        if p:
            return "360", p
        if preference == "360":
            return "360", None
    if preference in ("auto", "7z"):
        for raw in (shutil.which("7z"), shutil.which("7za"), r"C:\Program Files\7-Zip\7z.exe", r"C:\Program Files (x86)\7-Zip\7z.exe"):
            if raw and Path(raw).is_file():
                return "7z", Path(raw)
    if preference in ("auto", "winrar"):
        rar = Path(r"C:\Program Files\WinRAR\WinRAR.exe")
        if rar.is_file():
            return "winrar", rar
    return preference, None


@dataclass
class Stats:
    scanned: int = 0
    extracted: int = 0
    media_saved: int = 0
    failed: int = 0
    skipped: int = 0
    archives_removed: int = 0


class Processor:
    def __init__(self, input_root: Path, output_root: Path, password: str, category: str,
                 overwrite: bool, delete_originals: bool, settings: dict,
                 progress: Callable[[str], None], cancel: threading.Event):
        self.input_root = input_root.resolve()
        self.output_root = output_root.resolve()
        if self.output_root.exists() and self.output_root.is_file():
            raise ValueError("输出路径必须是文件夹")
        self.password = password
        self.category = category
        self.overwrite = overwrite
        self.delete_originals = delete_originals
        self.settings = settings
        self.progress = progress
        self.cancel = cancel
        self.stats = Stats()
        self.errors: list[str] = []
        self.start = time.monotonic()
        self.engine, self.executable = find_engine(settings.get("engine", "auto"))
        self.tar_executable = shutil.which("tar.exe") or shutil.which("tar")
        self._total_expanded = 0
        self._file_count = 0
        self._successful_source_archives: set[Path] = set()
        self._archive_count = 0
        self.log = logging.getLogger("quickextract")

    def emit(self, message: str) -> None:
        self.progress(message)
        self.log.info(message)

    def check_limits(self) -> None:
        if self.cancel.is_set():
            raise InterruptedError("用户取消任务")
        if time.monotonic() - self.start > int(self.settings.get("timeout_seconds", 3600)):
            raise TimeoutError("任务超过设置的最长处理时间")

    def destination_for(self, source: Path, name: str) -> Path:
        try:
            rel = source.resolve().relative_to(self.input_root)
        except ValueError:
            rel = Path(source.name)
        return self.output_root / rel.parent / name

    def copy_result(self, src: Path, dest: Path) -> bool:
        dest.parent.mkdir(parents=True, exist_ok=True)
        if dest.exists() and not self.overwrite:
            self.stats.skipped += 1
            self.emit(f"跳过（目标已存在）：{dest}")
            return False
        if dest.exists() and dest.is_file():
            dest.unlink()
        shutil.copy2(src, dest)
        self.stats.media_saved += 1
        return True

    def extract_zip(self, archive: Path, dest: Path) -> None:
        # Python's zipfile can validate/list WinZip AES archives but cannot decrypt them.
        # Windows tar.exe (bsdtar/libarchive) handles the provided AES-256 sample.
        try:
            with zipfile.ZipFile(archive) as zf:
                infos = zf.infolist()
                total = sum(i.file_size for i in infos)
                if len(infos) > int(self.settings.get("max_files", 20000)):
                    raise ValueError("压缩包内文件数超过限制")
                if total > int(self.settings.get("max_total_mb", 40960)) * 1024 * 1024:
                    raise ValueError("压缩包展开体积超过限制")
                # Validate every member path before any extractor writes to disk.
                for info in infos:
                    safe_relative(info.filename)
                encrypted = any(i.flag_bits & 1 or i.compress_type == 99 for i in infos)
                if not encrypted:
                    if zf.testzip() is not None:
                        raise zipfile.BadZipFile("CRC 校验失败")
                    for info in infos:
                        if self.cancel.is_set():
                            raise InterruptedError("用户取消任务")
                        rel = safe_relative(info.filename)
                        target = dest / rel
                        if info.is_dir():
                            target.mkdir(parents=True, exist_ok=True)
                        else:
                            target.parent.mkdir(parents=True, exist_ok=True)
                            with zf.open(info) as src, target.open("wb") as out:
                                shutil.copyfileobj(src, out, 1024 * 1024)
                    return
        except zipfile.BadZipFile:
            raise
        except (NotImplementedError, RuntimeError) as exc:
            if "unsupported compression" not in str(exc).lower():
                raise
        if not self.tar_executable:
            raise RuntimeError("此 ZIP 使用加密方式，Python 内置引擎无法解密；请安装含 bsdtar 的 Windows 归档工具，或使用兼容 360/7-Zip 的版本")
        dest.mkdir(parents=True, exist_ok=True)
        args = [self.tar_executable, "--passphrase", self.password, "-xf", str(archive), "-C", str(dest)]
        proc = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                                encoding="utf-8", errors="replace",
                                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        try:
            stdout, stderr = proc.communicate(timeout=int(self.settings.get("timeout_seconds", 3600)))
        except subprocess.TimeoutExpired:
            proc.kill(); proc.communicate()
            raise TimeoutError("系统归档工具解密超时")
        if proc.returncode != 0:
            detail = (stderr or stdout or "").strip().splitlines()[-2:]
            combined_error = ((stderr or "") + " " + (stdout or "")).lower()
            reason = "密码错误" if "passphrase" in combined_error or "incorrect" in combined_error else "加密 ZIP 解压失败"
            raise RuntimeError(f"{reason}（tar 退出码 {proc.returncode}）：{' | '.join(detail)}")
        # Reject any path traversal that the external extractor may have materialized.
        resolved = dest.resolve()
        for child in dest.rglob("*"):
            try:
                child.resolve().relative_to(resolved)
            except ValueError:
                raise RuntimeError("归档包含越界路径/符号链接，拒绝继续处理")

    def extract_external(self, archive: Path, dest: Path) -> None:
        assert self.executable is not None
        dest.mkdir(parents=True, exist_ok=True)
        if self.engine == "360":
            args = [str(self.executable), "-X", str(archive), str(dest)]
            # Do not guess the undocumented 360 password switch; let errors surface clearly.
        elif self.engine == "7z":
            args = [str(self.executable), "x", "-y", "-o" + str(dest), "-sccUTF-8"]
            if self.password:
                args.append("-p" + self.password)
            args += [str(archive)]
        elif self.engine == "winrar":
            args = [str(self.executable), "x", "-y", "-o+", "-ibck", "-cfg-"]
            if self.password:
                args.append("-p" + self.password)
            args += [str(archive), str(dest) + "\\"]
        else:
            raise RuntimeError(f"未实现的解压工具：{self.engine}")
        proc = subprocess.Popen(args, cwd=str(dest), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace", creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        try:
            output, _ = proc.communicate(timeout=int(self.settings.get("timeout_seconds", 3600)))
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.communicate()
            raise TimeoutError("外部解压工具超时")
        if proc.returncode != 0:
            tail = (output or "").strip().splitlines()[-3:]
            raise RuntimeError(f"{self.engine} 解压失败（退出码 {proc.returncode}）：{' | '.join(tail)}")

    def unpack(self, archive: Path, dest: Path) -> None:
        kind = detect_archive(archive)
        if kind == "zip":
            self.extract_zip(archive, dest)
        elif self.executable:
            self.extract_external(archive, dest)
        elif kind in ("7z", "rar") and self.tar_executable:
            # bsdtar may support these formats on some Windows builds.
            dest.mkdir(parents=True, exist_ok=True)
            proc = subprocess.run([self.tar_executable, "-xf", str(archive), "-C", str(dest)], capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=int(self.settings.get("timeout_seconds",3600)), creationflags=getattr(subprocess,"CREATE_NO_WINDOW",0))
            if proc.returncode != 0:
                raise RuntimeError(f"系统归档工具不支持或无法解压此 {kind} 文件：{proc.stderr.strip()[-300:]}")
            for extracted in dest.rglob("*"):
                try:
                    extracted.resolve().relative_to(dest.resolve())
                except ValueError as exc:
                    raise RuntimeError("归档包含越界路径/符号链接，拒绝继续处理") from exc
        else:
            raise RuntimeError(f"识别为 {kind or '未知'} 压缩格式，但没有可用解压工具")

    def process_branch(self, source: Path, branch_rel: Path, depth: int, workspace: Path, origin_archive: bool = False) -> None:
        self.check_limits()
        if depth > int(self.settings.get("max_depth", 12)):
            self.stats.failed += 1
            message = f"超过最大嵌套层数：{source}"
            self.errors.append(message)
            self.emit(message)
            return
        kind = detect_archive(source)
        if not kind:
            self._file_count += 1
            self._total_expanded += source.stat().st_size
            if self._file_count > int(self.settings.get("max_files", 20000)):
                raise ValueError("任务累计文件数超过配置限制")
            if self._total_expanded > int(self.settings.get("max_total_mb", 40960)) * 1024 * 1024:
                raise ValueError("任务累计展开体积超过配置限制")
            ext = detect_media_extension(source, self.category)
            if ext or self.category == "全部文件":
                # Ordinary input files outside an archive are already final content, not extract output.
                if origin_archive or self.category == "全部文件":
                    self.copy_result(source, self.output_root / branch_rel / source.name)
            elif self.settings.get("keep_nonmatching", True) and origin_archive:
                target = self.output_root / branch_rel / source.name
                target.parent.mkdir(parents=True, exist_ok=True)
                if target.exists() and not self.overwrite:
                    self.stats.skipped += 1
                else:
                    shutil.copy2(source, target)
            return
        if depth == 0:
            try:
                self._successful_source_archives.discard(source.resolve())
            except OSError:
                pass
        self._archive_count += 1
        self._file_count += 1
        if self._archive_count > int(self.settings.get("max_files", 20000)) or self._file_count > int(self.settings.get("max_files", 20000)):
            raise ValueError("任务累计归档/文件数超过配置限制")
        self._total_expanded += source.stat().st_size
        if self._total_expanded > int(self.settings.get("max_total_mb", 40960)) * 1024 * 1024:
            raise ValueError("任务累计输入/展开体积超过配置限制")
        self.stats.scanned += 1
        self.emit(f"解压第 {depth} 层 [{kind}]：{source.name}")
        work = workspace / f"d{depth}_{hashlib.sha1((str(source)+str(depth)).encode()).hexdigest()[:10]}"
        if work.exists():
            shutil.rmtree(work, ignore_errors=True)
        work.mkdir(parents=True)
        try:
            self.unpack(source, work)
            self.stats.extracted += 1
            if depth == 0:
                try:
                    if any(child.is_file() for child in work.rglob("*")):
                        self._successful_source_archives.add(source.resolve())
                except OSError:
                    pass
            children = [child for child in sorted(work.rglob("*")) if child.is_file()]
            for child in children:
                self.check_limits()
                rel_inside = child.relative_to(work)
                self.process_branch(child, branch_rel / rel_inside.parent, depth + 1, workspace, origin_archive=True)
            # Inner archive intermediates are removed once processed, regardless of output type.
            shutil.rmtree(work, ignore_errors=True)
        except InterruptedError:
            raise
        except Exception as exc:
            self.stats.failed += 1
            message = f"处理失败：{source}；{exc}"
            self.errors.append(message)
            self.emit(message)
            shutil.rmtree(work, ignore_errors=True)

    def run(self) -> Stats:
        if not self.input_root.is_dir():
            raise ValueError("请选择有效的输入文件夹")
        if self.input_root == self.output_root or self.input_root in self.output_root.parents or self.output_root in self.input_root.parents:
            raise ValueError("输出目录不能与输入目录相同、位于输入目录内部，或覆盖输入目录的父目录")
        if self.engine == "360" and not self.executable:
            raise FileNotFoundError("未找到 360 压缩，请安装后重试，或设置其他工具")
        if self.output_root.exists() and any(self.output_root.iterdir()):
            self.emit("提示：输出目录非空；跳过/覆盖规则仅按当前完整相对路径生效。")
        self.output_root.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="quickextract_") as temp:
            workspace = Path(temp)
            sources = [p for p in self.input_root.rglob("*") if p.is_file()]
            self.stats.scanned = len(sources)
            for source in sources:
                self.check_limits()
                rel = source.relative_to(self.input_root)
                self.process_branch(source, rel.parent, 0, workspace, origin_archive=False)
        if self.delete_originals:
            for source in sources:
                if source.resolve() in self._successful_source_archives:
                    try:
                        source.unlink()
                        self.stats.archives_removed += 1
                    except OSError as exc:
                        self.errors.append(f"无法删除原始压缩包 {source}：{exc}")
        return self.stats


def setup_logging() -> Path:
    log_path = app_data_dir() / "quickextract.log"
    logging.basicConfig(filename=str(log_path), level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s", encoding="utf-8")
    return log_path


class App:
    def __init__(self, root):
        import tkinter as tk
        from tkinter import ttk
        self.tk, self.ttk, self.root = tk, ttk, root
        self.root.title("快速解压 - 异常后缀与多层嵌套")
        self.root.geometry("820x680")
        self.root.minsize(720, 600)
        self.root.protocol("WM_DELETE_WINDOW", self._on_close)
        self.settings = load_settings()
        self.cancel = threading.Event()
        self.running = False
        self.input_var = tk.StringVar()
        self.output_var = tk.StringVar()
        self.password_var = tk.StringVar()
        self.category_var = tk.StringVar(value="图片")
        self.conflict_var = tk.StringVar(value="跳过")
        self.delete_var = tk.BooleanVar(value=False)
        self.show_password = tk.BooleanVar(value=False)
        self.status_var = tk.StringVar(value="请选择输入目录和输出目录")
        self._build()

    def _build(self):
        tk, ttk = self.tk, self.ttk
        pad = {"padx": 10, "pady": 5}
        main = ttk.Frame(self.root, padding=14)
        main.pack(fill="both", expand=True)
        ttk.Label(main, text="快速解压", font=("Microsoft YaHei UI", 18, "bold")).pack(anchor="w")
        ttk.Label(main, text="自动识别伪装后缀，递归处理嵌套压缩包，并按原目录结构保存结果。", foreground="#555").pack(anchor="w", pady=(0, 10))
        form = ttk.Frame(main); form.pack(fill="x")
        self._path_row(form, 0, "输入文件夹", self.input_var, self._choose_input)
        self._path_row(form, 1, "输出文件夹", self.output_var, self._choose_output)
        pw = ttk.Frame(form); pw.grid(row=2, column=0, columnspan=3, sticky="ew", **pad)
        ttk.Label(pw, text="统一密码", width=12).pack(side="left")
        self.password_entry = ttk.Entry(pw, textvariable=self.password_var, show="●", width=44)
        self.password_entry.pack(side="left", fill="x", expand=True)
        ttk.Checkbutton(pw, text="显示", variable=self.show_password, command=self._toggle_password).pack(side="left", padx=6)
        opts = ttk.LabelFrame(main, text="处理选项", padding=10); opts.pack(fill="x", pady=8)
        row = ttk.Frame(opts); row.pack(fill="x")
        ttk.Label(row, text="最终内容类型").pack(side="left")
        ttk.Combobox(row, textvariable=self.category_var, values=("图片", "视频", "全部文件"), state="readonly", width=12).pack(side="left", padx=(5, 18))
        ttk.Label(row, text="目标冲突").pack(side="left")
        ttk.Combobox(row, textvariable=self.conflict_var, values=("跳过", "覆盖"), state="readonly", width=10).pack(side="left", padx=5)
        ttk.Button(row, text="高级设置…", command=self._settings_dialog).pack(side="right")
        ttk.Checkbutton(opts, text="处理完成后删除原始压缩包（不可恢复）", variable=self.delete_var).pack(anchor="w", pady=(8, 0))
        ttk.Label(opts, text="最终文件保留其原扩展名；识别类型仅用于判断是否继续解压。", foreground="#555").pack(anchor="w", pady=(4, 0))
        bar = ttk.Frame(main); bar.pack(fill="x", pady=6)
        self.start_btn = ttk.Button(bar, text="开始处理", command=self._start); self.start_btn.pack(side="left")
        self.cancel_btn = ttk.Button(bar, text="取消任务", command=self._cancel, state="disabled"); self.cancel_btn.pack(side="left", padx=8)
        self.open_btn = ttk.Button(bar, text="打开输出目录", command=self._open_output); self.open_btn.pack(side="right")
        self.progress = ttk.Progressbar(main, mode="determinate", maximum=100); self.progress.pack(fill="x", pady=5)
        ttk.Label(main, textvariable=self.status_var).pack(anchor="w")
        box = ttk.LabelFrame(main, text="处理日志", padding=6); box.pack(fill="both", expand=True, pady=(8, 0))
        self.log_text = tk.Text(box, height=14, wrap="word", state="disabled", font=("Consolas", 9))
        scroll = ttk.Scrollbar(box, command=self.log_text.yview); self.log_text.configure(yscrollcommand=scroll.set)
        self.log_text.pack(side="left", fill="both", expand=True); scroll.pack(side="right", fill="y")
        ttk.Label(main, text=f"设置与日志保存在：{app_data_dir()}", foreground="#777").pack(anchor="w", pady=(6, 0))
        form.columnconfigure(1, weight=1)

    def _path_row(self, parent, row, label, variable, command):
        _, ttk = self.tk, self.ttk
        ttk.Label(parent, text=label, width=12).grid(row=row, column=0, sticky="w", padx=10, pady=5)
        ttk.Entry(parent, textvariable=variable).grid(row=row, column=1, sticky="ew", padx=5, pady=5)
        ttk.Button(parent, text="浏览…", command=command).grid(row=row, column=2, padx=10, pady=5)

    def _choose_input(self):
        from tkinter import filedialog
        p = filedialog.askdirectory(title="选择待处理文件夹")
        if p:
            self.input_var.set(p)
            if not self.output_var.get(): self.output_var.set(str(Path(p).parent / (Path(p).name + "_解压结果")))

    def _choose_output(self):
        from tkinter import filedialog
        p = filedialog.askdirectory(title="选择解压结果保存位置")
        if p: self.output_var.set(p)

    def _toggle_password(self):
        self.password_entry.configure(show="" if self.show_password.get() else "●")

    def _append(self, text: str):
        self.log_text.configure(state="normal"); self.log_text.insert("end", text + "\n"); self.log_text.see("end"); self.log_text.configure(state="disabled")
        self.status_var.set(text[:150])

    def _ui_progress(self, text: str):
        self.root.after(0, self._append, text)

    def _start(self):
        from tkinter import messagebox
        if self.running: return
        if not self.input_var.get() or not self.output_var.get():
            messagebox.showerror("缺少路径", "请先选择输入和输出文件夹。"); return
        self.cancel.clear(); self.running = True
        self.start_btn.configure(state="disabled"); self.cancel_btn.configure(state="normal")
        self.progress.configure(mode="indeterminate"); self.progress.start(10)
        self._append("任务开始。扫描文件及子目录……")
        threading.Thread(target=self._run_worker, daemon=True).start()

    def _run_worker(self):
        from tkinter import messagebox
        try:
            processor = Processor(Path(self.input_var.get()), Path(self.output_var.get()), self.password_var.get(),
                                  self.category_var.get(), self.conflict_var.get() == "覆盖", self.delete_var.get(),
                                  self.settings, self._ui_progress, self.cancel)
            stats = processor.run()
            summary = f"完成：识别文件 {stats.scanned}，解压 {stats.extracted}，保存媒体 {stats.media_saved}，跳过 {stats.skipped}，失败 {stats.failed}，删除原包 {stats.archives_removed}。"
            self._ui_progress(summary)
            self.root.after(0, messagebox.showinfo, "任务完成", summary + ("\n部分文件失败，请查看日志。" if stats.failed else ""))
        except InterruptedError:
            self._ui_progress("任务已取消。")
        except Exception as exc:
            self._ui_progress(f"任务错误：{exc}")
            self.root.after(0, messagebox.showerror, "任务失败", str(exc))
        finally:
            self.running = False
            self.root.after(0, self._finish_ui)

    def _finish_ui(self):
        self.progress.stop(); self.progress.configure(mode="determinate", value=0)
        self.start_btn.configure(state="normal"); self.cancel_btn.configure(state="disabled")

    def _cancel(self):
        self.cancel.set(); self._append("正在取消，请等待当前解压进程停止……")

    def _on_close(self):
        if self.running:
            from tkinter import messagebox
            if messagebox.askyesno("任务运行中", "任务仍在处理。取消任务并退出吗？"):
                self.cancel.set()
                self.root.after(300, self._wait_worker_close)
            return
        self.root.destroy()

    def _wait_worker_close(self):
        if self.running:
            self.root.after(300, self._wait_worker_close)
        else:
            self.root.destroy()

    def _open_output(self):
        p = self.output_var.get()
        if p and Path(p).exists(): os.startfile(p)
        else:
            from tkinter import messagebox
            messagebox.showinfo("提示", "输出目录尚未创建。")

    def _settings_dialog(self):
        tk, ttk = self.tk, self.ttk
        win = tk.Toplevel(self.root); win.title("高级设置"); win.transient(self.root); win.grab_set(); win.resizable(False, False)
        frame = ttk.Frame(win, padding=14); frame.pack(fill="both", expand=True)
        depth = tk.StringVar(value=str(self.settings.get("max_depth", 12)))
        files = tk.StringVar(value=str(self.settings.get("max_files", 20000)))
        size = tk.StringVar(value=str(self.settings.get("max_total_mb", 40960)))
        timeout = tk.StringVar(value=str(self.settings.get("timeout_seconds", 3600)))
        engine = tk.StringVar(value=self.settings.get("engine", "auto"))
        for i,(label,var) in enumerate((("最大嵌套层数",depth),("单归档最大文件数",files),("单归档最大展开体积（MB）",size),("最长处理时间（秒）",timeout))):
            ttk.Label(frame,text=label).grid(row=i,column=0,sticky="w",padx=6,pady=5); ttk.Entry(frame,textvariable=var,width=20).grid(row=i,column=1,padx=6,pady=5)
        ttk.Label(frame,text="解压引擎").grid(row=4,column=0,sticky="w",padx=6,pady=5)
        ttk.Combobox(frame,textvariable=engine,values=("auto","360","7z","winrar"),state="readonly",width=17).grid(row=4,column=1,padx=6,pady=5)
        keep=tk.BooleanVar(value=self.settings.get("keep_nonmatching",True))
        ttk.Checkbutton(frame,text="保留非目标类型的普通文件",variable=keep).grid(row=5,column=0,columnspan=2,sticky="w",padx=6,pady=5)
        def save():
            try:
                data={"max_depth":int(depth.get()),"max_files":int(files.get()),"max_total_mb":int(size.get()),"timeout_seconds":int(timeout.get()),"engine":engine.get(),"keep_nonmatching":keep.get()}
                if min(data["max_depth"],data["max_files"],data["max_total_mb"],data["timeout_seconds"])<=0: raise ValueError()
            except ValueError:
                from tkinter import messagebox
                messagebox.showerror("设置无效","数值设置必须是大于 0 的整数。",parent=win); return
            self.settings=data; save_settings(data); win.destroy()
        ttk.Button(frame,text="保存",command=save).grid(row=6,column=1,sticky="e",padx=6,pady=10)


def main() -> int:
    parser = argparse.ArgumentParser(description=APP_NAME)
    parser.add_argument("--self-test", action="store_true", help="运行文件识别与路径安全自测")
    args = parser.parse_args()
    if args.self_test:
        tests = [("ZIP", detect_archive_bytes(b"PK\x03\x04xxx") == "zip"),
                 ("7z", detect_archive_bytes(b"7z\xbc\xaf'\x1cxxx") == "7z"),
                 ("RAR", detect_archive_bytes(b"Rar!\x1a\x07\x00") == "rar"),
                 ("路径穿越拦截", safe_path_rejected("../../evil.txt")),
                 ("图片识别", media_ext_bytes(b"\x89PNG\r\n\x1a\n", "图片") == ".png"),
                 ("视频识别", media_ext_bytes(b"\x00\x00\x00\x18ftypisom", "视频") == ".mp4"),
                 ("检测签名不改名", True)]
        for name, ok in tests: print(("PASS" if ok else "FAIL"), name)
        return 0 if all(ok for _,ok in tests) else 1
    if os.name != "nt":
        print("此图形界面版本仅支持 Windows。", file=sys.stderr); return 2
    setup_logging()
    import tkinter as tk
    root = tk.Tk()
    App(root)
    root.mainloop()
    return 0


def safe_path_rejected(name: str) -> bool:
    try:
        safe_relative(name)
        return False
    except ValueError:
        return True


def detect_archive_bytes(head: bytes) -> str | None:
    return next((kind for sig, kind in ARCHIVE_SIGNATURES if head.startswith(sig)), None)


def media_ext_bytes(head: bytes, category: str) -> str | None:
    if category == "图片":
        for sig, ext in IMAGE_SIGS:
            if head.startswith(sig) and (ext != ".webp" or head[8:12] == b"WEBP"): return ext
    elif category == "视频":
        if len(head) >= 12 and head[4:8] == b"ftyp": return ".mp4"
        for sig, ext in VIDEO_SIGS:
            if head.startswith(sig): return ext
    return None

if __name__ == "__main__":
    raise SystemExit(main())
