import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { fileURLToPath } from 'node:url';
export default defineConfig({
  root: fileURLToPath(new URL('.', import.meta.url)), plugins: [react()],
  server: { host: '127.0.0.1', port: 1421, strictPort: true, fs: { allow: ['../..'] }, proxy: { '/api': process.env.QUICKEXTRACT_API_URL || 'http://127.0.0.1:8787' } },
  build: { outDir: 'dist', emptyOutDir: true }
});
