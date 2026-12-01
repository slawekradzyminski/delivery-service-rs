import { defineConfig } from 'vitest/config';

// Library build: one ES module, dist/remote.js, with Lit inlined, so the shell needs nothing
// from this build. delivery-service-rs embeds dist/ and serves it at /mfe/delivery/.
export default defineConfig({
  build: {
    lib: {
      entry: 'src/remote.ts',
      formats: ['es'],
      fileName: () => 'remote.js',
    },
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
  },
  test: {
    environment: 'happy-dom',
    globals: true,
  },
});
