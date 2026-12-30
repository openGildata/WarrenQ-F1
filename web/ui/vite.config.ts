import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// 仅构建脚本使用 Node 环境变量，前端无需额外安装 Node 类型包。
declare const process: { env: Record<string, string | undefined> };

// 单服务网关：浏览器只开 Rust :21956（dev/prod 同端口）。
// dev: Rust --dev 自动拉起 vite，HTTP 前端代理到 vite，HMR 经 Rust /__vite_hmr 专线代理；
//      直接开 :5173 调试时 /api、/rpc 回指 :21956（app-server 拒 Origin，必须经 Rust 跳）。
// build: outDir ../server/dist (Rust ServeDir hosts it)
export default defineConfig({
  plugins: [react()],
  // quill 2.x ships modern syntax that the root-pinned esbuild 0.28.1 cannot
  // downlevel-transform. Keep every esbuild pass (dev transform, dep
  // pre-bundling, build) on modern output; see build.target below.
  esbuild: { target: "esnext" },
  optimizeDeps: {
    include: ["quill"],
    esbuildOptions: { target: "esnext" },
  },
  server: {
    // 固定 127.0.0.1:5173（strictPort）：Rust --dev 自动拉起并代理到该地址，
    // 不能依赖 pnpm 的参数透传（`--` 会被原样转给 vite 导致 host 失效回落到 ::1）。
    host: "127.0.0.1",
    port: 5173,
    strictPort: true,
    // HMR 专线 path 与 Rust /__vite_hmr 对齐，保持浏览器同源 :21956。
    hmr: { path: "/__vite_hmr" },
    proxy: {
      // "/api/upstream/openSkill": {
      //   target: "http://127.0.0.1:9021",
      //   changeOrigin: true,
      //   // /api/upstream/openSkill/list/grouped → /openSkill/list/grouped
      //   rewrite: (p) => p.replace(/^\/api\/upstream\/openSkill/, "/openSkill"),
      // },
      // "/api/upstream/openExperts": {
      //   target: "http://127.0.0.1:9021",
      //   changeOrigin: true,
      //   // /api/upstream/openExperts/list/grouped → /openExperts/list/grouped
      //   rewrite: (p) =>
      //     p.replace(/^\/api\/upstream\/openExperts/, "/openExperts"),
      // },
      "/api": {
        target: process.env.XIAOQ_WEB_API ?? process.env.CODEX_WEB_API ?? "http://127.0.0.1:21956",
        changeOrigin: true,
      },
      "/rpc": {
        target: (process.env.XIAOQ_WEB_API ?? process.env.CODEX_WEB_API ?? "http://127.0.0.1:21956").replace(/^http/, "ws"),
        ws: true,
        changeOrigin: true,
      },
      // 图片/附件同源转发：直接开 :5173 调试时也回指 Rust，由 /group1 handler 再转 gildata。
      "/group1": {
        target: process.env.XIAOQ_WEB_API ?? process.env.CODEX_WEB_API ?? "http://127.0.0.1:21956",
        changeOrigin: true,
      },
    },
  },
  build: {
    outDir: "../server/dist",
    emptyOutDir: true,
    // quill 2.x ships modern syntax (destructuring etc.) that the root-pinned
    // esbuild 0.28.1 cannot downlevel-transform ("Transforming destructuring
    // ... is not supported yet"). Emit modern JS instead; the Rust-hosted
    // admin UI only needs evergreen browsers.
    target: "esnext",
  },
});
