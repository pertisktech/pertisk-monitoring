export const site = {
  name: "Pertisk Monitoring",
  tagline: "Kubernetes monitoring and logging",
  description: "Monitor Kubernetes clusters, logs, hardware, and application performance.",
  version: typeof __PERTISK_VERSION__ !== "undefined" ? __PERTISK_VERSION__ : "dev",
  appearanceKey: "pertisk-monitoring-appearance",
  workspace: { name: "Kubernetes", plan: "Monitoring workspace", initial: "P" },
};
