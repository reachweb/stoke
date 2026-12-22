import { fileURLToPath, URL } from 'node:url';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'vitest/config';

export default defineConfig({
    plugins: [react()],
    resolve: {
        alias: {
            '@': fileURLToPath(new URL('./resources/js', import.meta.url)),
        },
    },
    test: {
        environment: 'jsdom',
        globals: true,
        setupFiles: ['./resources/js/test/setup.ts'],
        include: ['resources/js/**/*.test.{ts,tsx}'],
        coverage: {
            provider: 'v8',
            include: ['resources/js/**/*.{ts,tsx}'],
            exclude: ['resources/js/test/**', 'resources/js/**/*.d.ts'],
            reporter: ['text-summary', 'json-summary', 'html'],
            reportsDirectory: './coverage',
            // Floors sit a little under the measured totals so the suite can only
            // ratchet upward. Raise them when coverage improves.
            thresholds: {
                lines: 77,
                statements: 74,
                functions: 72,
                branches: 68,
            },
        },
    },
});
