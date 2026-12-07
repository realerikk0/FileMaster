import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      followSymlinks: false,
      ignored: ["**/src-tauri/**", "**/artifacts/**", "**/.playwright-mcp/**"],
    },
  },
  envPrefix: ["VITE_", "TAURI_ENV_*"],
  build: {
    target: ["es2021", "chrome105", "safari13"],
    outDir: process.env.FILEMASTER_FRONTEND_DIST ?? "dist",
    sourcemap: true,
  },
});
