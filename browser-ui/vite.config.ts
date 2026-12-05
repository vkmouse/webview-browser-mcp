import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

// 前端 build 完的 dist/ 會在 Rust 編譯時用 include_dir! 打包進執行檔，
// 所以資源路徑一律用相對路徑，由 custom protocol 從根目錄提供。
export default defineConfig({
  plugins: [vue()],
  base: './',
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    assetsDir: 'assets',
  },
})
