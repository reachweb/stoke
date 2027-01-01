import { fileURLToPath, URL } from 'node:url';
import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
import laravel from 'laravel-vite-plugin';
import { defineConfig } from 'vite';

export default defineConfig({
    plugins: [
        laravel({
            input: ['resources/css/app.css', 'resources/js/app.tsx'],
            buildDirectory: 'vendor/stoke-cp',
            hotFile: 'public/vendor/stoke-cp/hot',
            refresh: ['resources/views/**', 'templates/**'],
        }),
        react(),
        tailwindcss(),
    ],
    resolve: {
        alias: {
            '@': fileURLToPath(new URL('./resources/js', import.meta.url)),
        },
    },
    build: {
        rolldownOptions: {
            output: {
                codeSplitting: {
                    includeDependenciesRecursively: false,
                    minSize: 12000,
                    groups: [
                        {
                            name: 'react-vendor',
                            test: /node_modules[\\/](?:react|react-dom|scheduler|use-sync-external-store)[\\/]/,
                            priority: 30,
                        },
                        {
                            name: 'lucide-icons',
                            test: /node_modules[\\/]lucide-react[\\/]/,
                            priority: 25,
                        },
                        {
                            name: 'tiptap-editor',
                            test: /node_modules[\\/](?:@tiptap|prosemirror-|lowlight|highlight\.js|orderedmap|rope-sequence|w3c-keyname|linkifyjs|@lezer)[\\/]/,
                            priority: 25,
                        },
                        {
                            name: 'pusher-realtime',
                            test: /node_modules[\\/]pusher-js[\\/]/,
                            priority: 25,
                        },
                    ],
                },
            },
        },
    },
});
