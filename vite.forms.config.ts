import { fileURLToPath, URL } from 'node:url';
import { defineConfig } from 'vite';

export default defineConfig({
    publicDir: false,
    build: {
        outDir: 'public/vendor/stoke-forms',
        emptyOutDir: true,
        minify: true,
        sourcemap: false,
        lib: {
            entry: fileURLToPath(new URL('./resources/forms/stoke-forms.ts', import.meta.url)),
            name: 'StokeForms',
            formats: ['iife'],
            fileName: () => 'forms.js',
        },
    },
});
