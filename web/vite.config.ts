import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";
import viteReact from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

function releaseVersion(): string {
  let version = process.env["PERTISK_BUILD_VERSION"]?.trim();
  const script = fileURLToPath(new URL("../scripts/version.py", import.meta.url));
  if (!version && existsSync(script)) {
    try {
      version = execFileSync("python3", [script], {
        encoding: "utf8",
        stdio: ["ignore", "pipe", "ignore"],
      }).trim();
    } catch {
      // Use the package version when Git or Python is unavailable.
    }
  }
  if (!version) {
    const manifest = JSON.parse(
      readFileSync(new URL("./package.json", import.meta.url), "utf8"),
    ) as { version: string };
    version = manifest.version;
  }
  return version.replace(/^v/, "");
}

export default defineConfig({
  define: {
    __PERTISK_VERSION__: JSON.stringify(releaseVersion()),
  },
  server: {
    port: 5173,
    proxy: {
      "/api": "http://127.0.0.1:8080",
      "/health": "http://127.0.0.1:8080",
    },
  },
  resolve: { tsconfigPaths: true },
  plugins: [tailwindcss(), viteReact()],
  build: { outDir: "dist" },
});
