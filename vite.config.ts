import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import { visualizer } from "rollup-plugin-visualizer";
import inspect from 'vite-plugin-inspect'
import { debugInfoTS } from '@the_dissidents/tauri-debug/vite-plugins';
import { debugInfoSvelte } from '@the_dissidents/tauri-debug/vite-plugins/svelte';

// @ts-expect-error - we don't have types for node
import path from 'path';

// https://vitejs.dev/config/
export default defineConfig(() => ({
    plugins: [
        debugInfoSvelte(),
        debugInfoTS(),
        svelte(),
        inspect(),
        visualizer({
            template: 'treemap',
            gzipSize: true,
        })
    ],

    // prevent vite from obscuring rust errors
    clearScreen: false,

    // tauri expects a fixed port, fail if that port is not available
    server: {
        port: 1422,
        strictPort: true,
        watch: {
            // tell vite to ignore watching `src-tauri`
            ignored: ["**/src-tauri/**"],
        },
    },
    esbuild: {
        supported: {
            'top-level-await': false //browsers can handle top-level-await features
        },
    },
    build: {
        sourcemap: true
    },
    resolve: {
        alias: {
            // @ts-expect-error -- we don't have types for import.meta
            '$lib': path.resolve(import.meta.dirname, './src/lib')
        }
    },
}));
