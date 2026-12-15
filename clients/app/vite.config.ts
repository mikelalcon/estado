import path from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const target = process.env.VITE_TARGET === "mobile" ? "mobile" : "web";
const host = process.env.TAURI_DEV_HOST;

export default defineConfig({
  plugins: [react(), tailwindcss()],
  define: {
    __ESTADO_TARGET__: JSON.stringify(target),
  },
  resolve: {
    alias: {
      "@estado/active-transport": path.resolve(
        __dirname,
        target === "mobile"
          ? "src/transport/mobileTransport.ts"
          : "src/transport/webTransport.ts",
      ),
    },
  },
  clearScreen: false,
  build: {
    sourcemap: false,
    target: "es2022",
  },
  server: {
    port: 1425,
    strictPort: true,
    host: host || false,
    proxy:
      target === "web"
        ? {
            "/v1": {
              target: process.env.ESTADO_API_URL || "http://127.0.0.1:8787",
              changeOrigin: true,
            },
            "/healthz": {
              target: process.env.ESTADO_API_URL || "http://127.0.0.1:8787",
              changeOrigin: true,
            },
          }
        : undefined,
  },
});
