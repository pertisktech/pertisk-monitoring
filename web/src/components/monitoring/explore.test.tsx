import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { LogRecord } from "@/lib/api";
import { VirtualLogs } from "./explore";

const logs: LogRecord[] = Array.from({ length: 200 }, (_, i) => ({
  timestamp: 1000 + i,
  record_id: String(i),
  resource: {
    cluster_id: "default",
    node: "node",
    namespace: "default",
    workload_kind: "",
    workload_name: "",
    pod: "web",
    pod_uid: "pod",
    container: "web",
    labels: {},
  },
  severity: "info",
  stream: "stdout",
  message: `message ${i}`,
  attributes: {},
  trace_id: "",
}));

describe("VirtualLogs", () => {
  it("renders visible logs and loads later rows when scrolling", () => {
    const select = vi.fn();
    const { container } = render(<VirtualLogs logs={logs} onSelect={select} />);
    expect(screen.getByText("message 0")).toBeInTheDocument();
    expect(screen.queryByText("message 150")).not.toBeInTheDocument();
    const list = container.querySelector(".mon-logs")!;
    fireEvent.scroll(list, { target: { scrollTop: 150 * 42 } });
    fireEvent.click(screen.getByText("message 150"));
    expect(select).toHaveBeenCalledWith(logs[150]);
  });
});
