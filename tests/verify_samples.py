"""Verify packaged worker against the two user samples in a workspace-local scratch directory."""
import getpass
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
EXPECTED = {'1.jpg', '12.jpg', '123.jpg'}
DIGEST = '1654ff55df06002b052e6cb95da5e7cbce8c0b51d02cb199424d9219465f3ca3'


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def main():
    worker = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / 'release/QuickExtract/quickextract-worker.exe'
    if not worker.is_file():
        raise SystemExit(f'Worker missing: {worker}')
    scratch = ROOT / '.build-tools/temp'
    scratch.mkdir(parents=True, exist_ok=True)
    sources = [ROOT / 'docs' / 'docs.zi删.png', ROOT / 'docs' / '123' / '1.zi1']
    originals = {p: digest(p) for p in sources}
    password = os.environ.get('QUICKEXTRACT_SAMPLE_PASSWORD') or getpass.getpass('Sample password: ')
    with tempfile.TemporaryDirectory(prefix='sample-', dir=scratch) as directory:
        input_path = Path(directory) / 'input'
        for source in sources:
            destination = input_path / source.relative_to(ROOT / 'docs')
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, destination)
        output = Path(directory) / 'output'
        request = {
            'id': 'sample-verification', 'input': str(input_path), 'output': str(output),
            'password': password, 'overwrite': False, 'delete_source': False, 'engine': 'auto',
            'media': 'image', 'keep_other': False,
            'limits': {'max_bytes': 64 * 1024 * 1024, 'max_entries': 200, 'max_depth': 8},
        }
        result = subprocess.run([worker], input=json.dumps(request) + '\n', encoding='utf-8',
                                capture_output=True, check=True, timeout=90,
                                env={**os.environ, 'TEMP': directory, 'TMP': directory})
        report = json.loads(result.stdout.splitlines()[-1])
        assert report['ok'], report.get('error')
        assert report['source_count'] == 2 and report['archive_count'] == 5, report
        files = sorted(p for p in output.rglob('*') if p.is_file())
        assert len(files) == 3 and {p.name for p in files} == EXPECTED, files
        assert any(p.relative_to(output).parts[0] == '123' and p.name == '1.jpg' for p in files), files
        for path in files:
            with path.open('rb') as stream:
                assert stream.read(6) in (b'GIF87a', b'GIF89a'), path
            assert digest(path) == DIGEST, path
        assert all(digest(path) == original for path, original in originals.items())
        print(json.dumps({'engine': report.get('engine'), 'archive_count': report['archive_count'],
                          'files': [p.relative_to(output).as_posix() for p in files],
                          'content_sha256': DIGEST, 'sources_unchanged': True}, ensure_ascii=True))


if __name__ == '__main__':
    main()
