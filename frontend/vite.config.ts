import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';
import pkg from './package.json' with { type: 'json' };

export default defineConfig({
  plugins: [react(), tailwindcss()],
  // The app version shown in the UI comes from package.json (kept equal to Cargo.toml).
  define: { __APP_VERSION__: JSON.stringify(pkg.version) },
  server: {
    host: '127.0.0.1',
    port: 5173,
    // The proxy below knows this address only.
    strictPort: true,
    proxy: {
      '/api': {
        target: 'http://127.0.0.1:8000',
        changeOrigin: true,
        ws: true,
        // Orchid answers its own page only (06 §1). In development that is
        // the page served here, and no other one.
        configure: (proxy) => {
          const asOurs = (out: { setHeader: (k: string, v: string) => void }, req: { headers: { origin?: string } }) => {
            if (req.headers.origin === 'http://127.0.0.1:5173') out.setHeader('origin', 'http://127.0.0.1:8000');
          };
          proxy.on('proxyReq', asOurs);
          proxy.on('proxyReqWs', asOurs);
        },
      },
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
  },
});
