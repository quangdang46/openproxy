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
  // Static dashboard served by the Rust binary (no canonical origin;
  // Astro.site is unused). Repo: https://github.com/quangdang46/openproxy
  site: 'https://github.com/quangdang46/openproxy',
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
    worker: {
      // Vite only minifies worker bundles when build.minify is 'oxc';
      // with 'terser' (below) it passes minify: undefined to Rolldown,
      // so the Monaco editor/json workers shipped identifier-mangled
      // but pretty-printed (~1.03 MB combined, ~28k lines). Vite spreads
      // worker rolldownOptions.output after its own minify default, so
      // setting it here minifies workers with Rolldown/oxc while the
      // main bundle keeps terser (drop_console etc.).
      rolldownOptions: {
        output: {
          minify: true,
        },
      },
    },
    build: {
      // Optimize bundle size
      rollupOptions: {
        output: {
          // Rolldown code-splitting groups with priorities, replacing the
          // old manualChunks function: manualChunks becomes a single
          // group whose includeDependenciesRecursively (default true)
          // let recharts-vendor claim the use-sync-external-store shim
          // as its dependency, so utils-vendor (zustand, loaded by every
          // page via the theme/settings stores) statically imported the
          // whole 478 KB recharts chunk on login/landing/dashboard too.
          // Higher-priority groups claim shared modules first.
          codeSplitting: {
            groups: [
              {
                name: 'react-vendor',
                test: /node_modules\/(react|react-dom|react-is)\//,
                priority: 40,
              },
              {
                // zustand + its use-sync-external-store shim (also a
                // recharts dependency). marked is lazy with
                // ChangelogModal.
                name: 'utils-vendor',
                test: /node_modules\/(zustand|use-sync-external-store)\//,
                priority: 30,
              },
              {
                // Leaf UI primitives: the shared 'components' chunk is
                // the union of every modal/card any page imports through
                // the @/shared/components barrel (154 KB), and pages
                // using only Button/Card/Input (login) paid for all of
                // it. Primitives import nothing from the barrel, so this
                // split cannot create a chunk cycle; pages that do use
                // a modal simply load both chunks as before.
                name: 'ui-primitives',
                test: /\/src\/shared\/(components\/(Button|Card|Input|Modal|Badge|Toggle|Select|Loading|LoadError|SegmentedControl|Tooltip|Portal)\.tsx|utils\/cn\.ts|hooks\/useDialogFocus\.ts)$/,
                priority: 20,
              },
              {
                // recharts (usage/pxpipe) is lazy-loaded per page; the
                // previous single 'ui-vendor' chunk (recharts+xyflow+
                // monaco-react, 555 KB) forced every lazy page to
                // download all three libraries. xyflow deliberately has
                // no group: naming one made Astro attach xyflow's CSS
                // (15.5 KB) to every dashboard page, login included.
                name: 'recharts-vendor',
                test: /node_modules\/recharts\//,
                priority: 10,
              },
            ],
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
