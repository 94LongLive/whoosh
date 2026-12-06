import { defineConfig } from 'vite';
import { whooshOfflineLanPlugin } from './vite-offline-lan.mjs';

export default defineConfig({
  plugins: [whooshOfflineLanPlugin()],
  server: {
    host: '0.0.0.0',
    port: 5133,
  },
  preview: {
    host: '0.0.0.0',
    port: 5133,
  },
});
