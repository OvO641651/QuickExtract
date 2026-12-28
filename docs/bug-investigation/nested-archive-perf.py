import json, shutil, tempfile, time, zipfile
from pathlib import Path

root = Path(tempfile.mkdtemp(prefix='qe-nested-perf-', dir='E:\\QuickExtract\\workspace'))
try:
    fixture = root / 'fixture'
    stage = root / 'stage'
    output = root / 'output'
    fixture.mkdir(); stage.mkdir(); output.mkdir()
    payload = (b'GIF89a' + bytes(range(256))) * (8 * 1024 * 1024 // 262 + 1)
    payload = payload[:8 * 1024 * 1024]
    t0 = time.perf_counter()
    inner_paths = []
    for i in range(2):
        p = fixture / f'inner-{i}.zip'
        with zipfile.ZipFile(p, 'w', compression=zipfile.ZIP_STORED) as z:
            z.writestr(f'payload-{i}.gif', payload)
        inner_paths.append(p)
    with zipfile.ZipFile(fixture / 'outer.zip', 'w', compression=zipfile.ZIP_DEFLATED, compresslevel=6) as z:
        for i, p in enumerate(inner_paths):
            z.write(p, f'nested/inner-{i}.zip')
        z.writestr('media.gif', payload[:1024 * 1024])
    create_ms = (time.perf_counter() - t0) * 1000
    outer = fixture / 'outer.zip'
    outer_size = outer.stat().st_size
    inner_sizes = [p.stat().st_size for p in inner_paths]
    phases = []
    for run in range(5):
        run_stage = stage / str(run); run_out = output / str(run)
        run_stage.mkdir(); run_out.mkdir()
        t = time.perf_counter()
        with open(outer, 'rb') as f:
            f.seek(max(0, outer_size - 1024 * 1024)); f.read(1024 * 1024)
            f.seek(0); f.read(min(128 * 1024 * 1024, outer_size))
        scan_ms = (time.perf_counter() - t) * 1000
        t = time.perf_counter()
        with zipfile.ZipFile(outer) as z:
            infos = [z.getinfo(n) for n in z.namelist()]
        candidate_ms = (time.perf_counter() - t) * 1000
        t = time.perf_counter(); staged = []
        with zipfile.ZipFile(outer) as z:
            for info in infos:
                target = run_stage / info.filename; target.parent.mkdir(parents=True, exist_ok=True)
                with z.open(info) as src, open(target, 'wb') as dst:
                    shutil.copyfileobj(src, dst, 64 * 1024)
                staged.append(target)
        decode_stage_ms = (time.perf_counter() - t) * 1000
        t = time.perf_counter(); committed = 0
        for src in staged:
            dst = run_out / src.relative_to(run_stage); dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst); committed += dst.stat().st_size
        commit_ms = (time.perf_counter() - t) * 1000
        phases.append({'run': run + 1, 'scan_ms': scan_ms, 'candidate_probe_ms': candidate_ms,
                       'zip_decode_and_stage_ms': decode_stage_ms, 'commit_ms': commit_ms,
                       'decoded_bytes': committed})
    print(json.dumps({'root': str(root), 'create_ms': create_ms, 'outer_size': outer_size,
                      'inner_sizes': inner_sizes, 'payload_each': len(payload), 'runs': phases}, indent=2))
finally:
    shutil.rmtree(root, ignore_errors=True)
