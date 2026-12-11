import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig, type Plugin } from "vite";

// `pnpm dev` proxies the API to a phone or to the simulator
// (PHONE_URL=http://10.0.0.5 pnpm dev; the default is the host example server).
const target = process.env.PHONE_URL ?? "http://127.0.0.1:8480";

/// The compact build (`pnpm build:compact`) leaves out the embedded fonts,
/// which take flash the devices that embed the build do not have;
/// monospace text falls back to the system's font.
function noFonts(): Plugin {
  return {
    name: "no-fonts",
    enforce: "pre",
    transform(code, id) {
      if (id.endsWith(".css")) return code.replace(/@font-face\s*{[^}]*}/g, "");
    },
  };
}

export default defineConfig(({ mode }) => ({
  plugins: [react(), tailwindcss(), mode === "compact" && noFonts()],
  build: {
    outDir: mode === "compact" ? "dist-compact" : "dist",
    target: "es2022",
    sourcemap: false,
    cssCodeSplit: false,
    chunkSizeWarningLimit: 700,
  },
  server: {
    proxy: {
      "^/opendeskphone\\.v1\\..*": { target, changeOrigin: false },
      "/upload": { target, changeOrigin: false },
    },
  },
}));
