import { describe, expect, it } from "vitest";
import { formatBytes, formatEta, progress } from "./format";

describe("transfer display values", () => {
  it("formats binary sizes without invalid or overflowing units", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(8 * 1024 ** 2)).toBe("8.0 MiB");
    expect(formatBytes(10 * 1024 ** 3)).toBe("10.0 GiB");
    expect(formatBytes(-1)).toBe("—");
    expect(formatBytes(Number.NaN)).toBe("—");
  });
  it("does not report a zero-byte task complete before receiver confirmation", () => {
    expect(
      progress({ state: "verifying", total_bytes: 0, completed_bytes: 0 }),
    ).toBe(0);
    expect(
      progress({ state: "completed", total_bytes: 0, completed_bytes: 0 }),
    ).toBe(100);
    expect(
      progress({
        state: "transferring",
        total_bytes: 100,
        completed_bytes: 500,
      }),
    ).toBe(100);
  });
  it("keeps an unknown remaining time distinct from an actual short transfer", () => {
    expect(formatEta(null)).toBe("计算中");
    expect(formatEta(0)).toBe("1 秒");
    expect(formatEta(90)).toBe("2 分钟");
  });
});
