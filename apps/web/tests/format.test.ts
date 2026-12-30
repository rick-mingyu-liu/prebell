import { describe, expect, it } from "vitest";
import { dirOf, figureChange, fmtPct, fmtPoint, fmtPrice, fmtUsd, fmtUsdPerShare, round2 } from "../src/lib/format";

describe("fmtPrice", () => {
  it("uses 2 decimals and thousands separators", () => {
    expect(fmtPrice(7665.5)).toBe("7,665.50");
    expect(fmtPrice(66.96)).toBe("66.96");
    expect(fmtPrice(2849.89990234375)).toBe("2,849.90");
    expect(fmtPrice(52440)).toBe("52,440.00");
  });
});

describe("fmtPct", () => {
  it("signs with + and U+2212", () => {
    expect(fmtPct(1.1445)).toBe("+1.14%");
    expect(fmtPct(-2.6799)).toBe("−2.68%");
  });
  it("shows no sign when it rounds to 0.00", () => {
    expect(fmtPct(0)).toBe("0.00%");
    expect(fmtPct(0.004)).toBe("0.00%");
    expect(fmtPct(-0.004)).toBe("0.00%");
  });
});

describe("fmtPoint", () => {
  it("signs with + and U+2212", () => {
    expect(fmtPoint(24.75)).toBe("+24.75");
    expect(fmtPoint(-88.75)).toBe("−88.75");
    expect(fmtPoint(1234.5)).toBe("+1,234.50");
  });
  it("shows no sign for zero", () => {
    expect(fmtPoint(0)).toBe("0.00");
    expect(fmtPoint(-0.004)).toBe("0.00");
  });
});

describe("dirOf", () => {
  it("follows change_pct, flat when it rounds to 0.00", () => {
    expect(dirOf(0.5)).toBe("up");
    expect(dirOf(-0.5)).toBe("down");
    expect(dirOf(0.004)).toBe("flat");
    expect(dirOf(-0.004)).toBe("flat");
    expect(dirOf(0)).toBe("flat");
    expect(dirOf(0.005)).toBe("up");
  });
});

describe("round2", () => {
  it("rounds half away from zero, symmetrically", () => {
    expect(round2(0.125)).toBe(0.13);
    expect(round2(-0.125)).toBe(-0.13);
    expect(round2(0.005)).toBe(0.01);
    expect(round2(-0.005)).toBe(-0.01);
  });
  it("never returns negative zero", () => {
    expect(Object.is(round2(-0.001), 0)).toBe(true);
    expect(Object.is(round2(-0), 0)).toBe(true);
  });
});

describe("symmetry and edge cases", () => {
  it("formats mirrored values mirrored", () => {
    expect(fmtPct(0.125)).toBe("+0.13%");
    expect(fmtPct(-0.125)).toBe("\u22120.13%");
    expect(fmtPct(-0.005)).toBe("\u22120.01%");
    expect(dirOf(-0.005)).toBe("down");
    expect(dirOf(0.005)).toBe("up");
  });
  it("shows no sign or negative zero for tiny negatives", () => {
    expect(fmtPct(-0.001)).toBe("0.00%");
    expect(fmtPoint(-0.001)).toBe("0.00");
    expect(fmtPrice(-0.001)).toBe("0.00");
    expect(fmtPrice(-0)).toBe("0.00");
  });
  it("uses U+2212 for negative prices and never an ASCII hyphen", () => {
    expect(fmtPrice(-12.5)).toBe("\u221212.50");
    for (const s of [fmtPct(-3), fmtPoint(-3), fmtPrice(-3), fmtPct(-0.001)]) expect(s).not.toContain("-");
  });
  it("returns an em dash for non-finite input", () => {
    for (const n of [NaN, Infinity, -Infinity]) {
      expect(fmtPct(n)).toBe("\u2014");
      expect(fmtPrice(n)).toBe("\u2014");
      expect(fmtPoint(n)).toBe("\u2014");
      expect(dirOf(n)).toBe("flat");
    }
  });
});

describe("fmtPoint with dir", () => {
  it("shows a flat quote's point change unsigned", () => {
    expect(fmtPoint(0.3, "flat")).toBe("0.30");
    expect(fmtPoint(-0.3, "flat")).toBe("0.30");
  });
  it("puts the sign of dir on the magnitude", () => {
    expect(fmtPoint(24.75, "up")).toBe("+24.75");
    expect(fmtPoint(-88.75, "down")).toBe("\u221288.75");
    expect(fmtPoint(0.3, "down")).toBe("\u22120.30");
  });
});

describe("reported figures", () => {
  it.each([
    [115_844_000_000, "$115.84B", "1,158.44 亿"],
    [787_000_000, "$787M", "7.87 亿"],
    [-1_054_000_000, "−$1.05B", "−10.54 亿"],
    // The unit follows the rounded number: 1000 million is a billion, 10000 万 is 1 亿.
    [1_000_000_000, "$1.00B", "10.00 亿"],
    [999_500_000, "$1.00B", "10.00 亿"],
    [999_499_999, "$999M", "9.99 亿"],
    [100_000_000, "$100M", "1.00 亿"],
    [99_995_000, "$100M", "1.00 亿"],
    [99_994_999, "$100M", "9,999 万"],
    [-87_400_000, "−$87M", "−8,740 万"],
    // Under a million: whole dollars.
    [1_000_000, "$1M", "100 万"],
    [999_999, "$999,999", "999,999"],
    [-483_000, "−$483,000", "−483,000"],
    [0, "$0", "0"],
    [-0.4, "$0", "0"],
    [1_234_000_000_000, "$1,234.00B", "12,340.00 亿"],
    [NaN, "—", "—"],
  ])("%d is %s and %s", (n, en, zh) => {
    expect(fmtUsd(n, "en")).toBe(en);
    expect(fmtUsd(n, "zh")).toBe(zh);
  });

  it("per share, to the cent", () => {
    expect(fmtUsdPerShare(2.7, "en")).toBe("$2.70");
    expect(fmtUsdPerShare(2.7, "zh")).toBe("2.70");
    expect(fmtUsdPerShare(-0.09, "en")).toBe("−$0.09");
    expect(fmtUsdPerShare(-0.09, "zh")).toBe("−0.09");
    expect(fmtUsdPerShare(-0.004, "en")).toBe("$0.00");
    expect(fmtUsdPerShare(Infinity, "en")).toBe("—");
  });

  it("the change to 1 decimal, only between two figures above zero", () => {
    expect(figureChange(96_221, 115_844)).toEqual({ text: "+20.4%", dir: "up" });
    expect(figureChange(1000, 993)).toEqual({ text: "−0.7%", dir: "down" });
    expect(figureChange(1, 21)?.text).toBe("+2,000.0%");
    // No sign and no colour when it rounds to zero.
    expect(figureChange(100_000, 99_960)).toEqual({ text: "0.0%", dir: "flat" });
    for (const [a, b] of [[-1, 1], [1, -1], [-2, -1], [0, 1], [1, 0]]) expect(figureChange(a, b)).toBeNull();
  });
});
