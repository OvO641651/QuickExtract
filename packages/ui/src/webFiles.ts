// Capture DataTransferItem entries before the drag event is released. Calling
// webkitGetAsEntry after the first await often returns null in Chromium.
interface DropEntry {
  isFile: boolean;
  isDirectory: boolean;
  name: string;
  file?: (success: (file: File) => void, error?: (reason: DOMException) => void) => void;
  createReader?: () => { readEntries: (success: (entries: DropEntry[]) => void, error?: (reason: DOMException) => void) => void };
}

function withPath(file: File, path: string): File {
  // File.webkitRelativePath is a read-only prototype getter; an own property
  // preserves the path for bridge.start without buffering/copying file bytes.
  if (file.webkitRelativePath === path) return file;
  Object.defineProperty(file, 'webkitRelativePath', { configurable: true, value: path });
  return file;
}
function entries(reader: ReturnType<NonNullable<DropEntry['createReader']>>): Promise<DropEntry[]> {
  return new Promise((resolve, reject) => reader.readEntries(resolve, reject));
}
async function visit(entry: DropEntry, parent: string): Promise<File[]> {
  const path = parent ? `${parent}/${entry.name}` : entry.name;
  if (entry.isFile && entry.file) {
    const file = await new Promise<File>((resolve, reject) => entry.file!(resolve, reject));
    return [withPath(file, path)];
  }
  if (!entry.isDirectory || !entry.createReader) return [];
  const reader = entry.createReader();
  const children: DropEntry[] = [];
  // readEntries returns batches (typically at most 100 entries); keep reading.
  for (;;) { const batch = await entries(reader); if (!batch.length) break; children.push(...batch); }
  const collected = await Promise.all(children.map(child => visit(child, path)));
  return collected.flat();
}

export function collectDrop(dt: DataTransfer): Promise<File[]> {
  const fallback = Array.from(dt.files);
  const items = Array.from(dt.items || []);
  const pairs: { entry: DropEntry | null; fallback: File | null }[] = items.filter(item => item.kind === 'file').map(item => ({ entry: (item.webkitGetAsEntry?.() || null) as DropEntry | null, fallback: item.getAsFile() }));
  const roots = pairs.map(pair => pair.entry).filter((item): item is DropEntry => item !== null);
  // FileSystemEntry API unavailable on Safari: retain ordinary dropped files.
  if (!roots.length) return Promise.resolve(fallback);
  const loose = pairs.filter(pair => !pair.entry && pair.fallback).map(pair => pair.fallback!);
  return Promise.all(roots.map(root => visit(root, ''))).then(groups => [...groups.flat(), ...loose]);
}
