import { describe, expect, it } from "vitest";
import { expandRange, formatValue } from "./api";

describe("monitoring API helpers", () => {
  it("expands relative time ranges", () => {
    const result = expandRange({ range_minutes: 15, namespace: "demo" }) as Record<string, number>;
    expect(result["to"]! - result["from"]!).toBe(15 * 60_000 + 60_000);
    expect(result).not.toHaveProperty("range_minutes");
  });

  it("formats metric units and missing values", () => {
    expect(formatValue(1024, "bytes")).toBe("1.0 KiB");
    expect(formatValue(null)).toBe("—");
  });
});
