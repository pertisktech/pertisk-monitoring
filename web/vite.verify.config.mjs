import base from "./vite.config.ts";
export default {
  ...base,
  root: "/Users/dotnetnat/projects/pertisk-tech/pertisk-monitoring/web",
  server: {
    host: "127.0.0.1",
    port: 5173,
    proxy: {
      "/api": {
        target: "https://localhost:8443",
        secure: false,
        changeOrigin: true,
        configure(proxy) {
          proxy.on("proxyReq", (req) => {
            if (req.getHeader("origin")) req.setHeader("origin", "https://localhost:8443");
          });
        },
      },
      "/health": { target: "https://localhost:8443", secure: false, changeOrigin: true },
    },
  },
};
