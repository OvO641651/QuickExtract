"""Optional acceptance check for the large nested 7z sample in docs/新建文件夹.

Set QUICKEXTRACT_7Z_SAMPLE_PASSWORD to the 7z sample password. The sample itself is not
committed to Git because it is larger than GitHub's normal file limit.
"""
import getpass
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
INPUT = ROOT / 'docs' / '新建文件夹'


def main() -> int:
    worker = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / 'release/QuickExtract/quickextract-worker.exe'
    if not worker.is_file():
        raise SystemExit(f'Worker missing: {worker}')
    if not INPUT.is_dir() or not any(INPUT.glob('*.7z')):
        print('Sample directory not found; skipping 7z acceptance.')
        return 0
    password = os.environ.get('QUICKEXTRACT_7Z_SAMPLE_PASSWORD') or getpass.getpass('7z sample password: ')
    scratch = ROOT / '.build-tools' / 'temp'
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='verify-7z-', dir=scratch) as directory:
        output = Path(directory) / 'output'
        request = {
            'id': 'verify-7z', 'input': str(INPUT), 'output': str(output),
            'password': password, 'overwrite': False, 'media': 'image',
            'keep_other': False, 'delete_source': False, 'nested_min_bytes': 0,
            'limits': {'max_bytes': 4 * 1024 * 1024 * 1024, 'max_entries': 100_000, 'max_depth': 20},
        }
        result = subprocess.run(
            [str(worker)], input=json.dumps(request) + '\n', text=True,
            encoding='utf-8', capture_output=True, check=True, timeout=300,
            env={**os.environ, 'TEMP': directory, 'TMP': directory},
        )
        report = json.loads(result.stdout.splitlines()[-1])
        assert report['ok'], report.get('error')
        assert report['source_count'] == 1, report
        assert report['archive_count'] == 3, report
        assert report['engine'] == 'rust-zip+7zip', report
        assert report['skipped'] == 4, report
        files = sorted(path for path in output.rglob('*') if path.is_file())
        assert len(files) == 200, len(files)
        assert all(path.suffix.lower() == '.jpg' for path in files), files[:5]
        print(json.dumps({
            'source_count': report['source_count'],
            'archive_count': report['archive_count'],
            'outputs': len(files),
            'skipped': report['skipped'],
            'engine': report['engine'],
        }, ensure_ascii=True))
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
