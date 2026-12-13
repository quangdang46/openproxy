import { defineConfig } from 'astro/config';
import react from '@astrojs/react';
import path from 'node:path';

export default defineConfig({
  integrations: [
    react({
      // Optimize React integration
    }),
  ],
  // Disable HMR to avoid WebSocket issues during development
  devToolbar: {
    enabled: false,
  },
  output: 'static',
  site: 'https://github.com/yourusername/openproxy-rust',
  base: '/',
  compressHTML: true,
  build: {
    format: 'file', // Better for simple routing
    inlineStylesheets: 'auto', // Better for caching
  },
  vite: {
    server: {
      hmr: false,
      // Dev-only: forward backend API + asset routes to the Rust server on :4623
      // so the dashboard works when running `astro dev` on :4624 against a
      // separate `cargo run -- --port 4623` process.
      proxy: {
        '/api': { target: 'http://127.0.0.1:4623', changeOrigin: true },
        '/v1': { target: 'http://127.0.0.1:4623', changeOrigin: true },
        '/health': { target: 'http://127.0.0.1:4623', changeOrigin: true },
        '/oauth': { target: 'http://127.0.0.1:4623', changeOrigin: true },
      },
    },
    resolve: {
      alias: {
        '@': path.resolve('./src'),
      },
    },
    optimizeDeps: {
      include: ['react', 'react-dom', 'react-is'],
    },
    build: {
      // Optimize bundle size
      rollupOptions: {
        output: {
          manualChunks(id) {
            if (/node_modules\/(react|react-dom|react-is)\//.test(id)) return 'react-vendor';
            // recharts (usage/pxpipe) is lazy-loaded per page; the previous
            // single 'ui-vendor' chunk (recharts+xyflow+monaco-react,
            // 555 KB) forced every lazy page to download all three
            // libraries. xyflow deliberately has no manual chunk: naming
            // one made Astro attach xyflow's CSS (15.5 KB) to every
            // dashboard page, login included.
            if (/node_modules\/recharts\//.test(id)) return 'recharts-vendor';
            // zustand only: marked is lazy with ChangelogModal, lowdb is
            // not imported by the client at all.
            if (/node_modules\/zustand\//.test(id)) return 'utils-vendor';
          },
        },
      },
      // Enable minification
      minify: 'terser',
      terserOptions: {
        compress: {
          drop_console: true,
          drop_debugger: true,
          pure_funcs: ['console.log', 'console.info'],
        },
        mangle: {
          safari10: true,
        },
      },
    },
  },
});
