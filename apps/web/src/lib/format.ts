import type { Lang } from "./posts";

export type Dir = "up" | "down" | "flat";

/** U+2212, so the sign lines up with "+" in tabular numerals. */
const MINUS = "−";
/** Shown in place of a number that is not finite. */
const DASH = "—";

const num = new Intl.NumberFormat("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 });

/**
 * Rounds to 2 decimals, half away from zero, so +x and -x always round to
 * mirrored values. Never returns -0. Every formatter here goes through it, so
 * the sign, the direction and the text cannot disagree.
 */
export function round2(n: number): number {
  const r = Math.sign(n) * (Math.round(Math.abs(n) * 100) / 100);
  return r === 0 ? 0 : r;
}

/** "7,665.50" ("−" for negatives, "—" when not finite). */
export function fmtPrice(n: number): string {
  if (!Number.isFinite(n)) return DASH;
  const r = round2(n);
  return `${r < 0 ? MINUS : ""}${num.format(Math.abs(r))}`;
}

function signed(n: number, suffix: string, dir?: Dir): string {
  if (!Number.isFinite(n)) return DASH;
  const r = round2(n);
  const d = dir ?? (r === 0 ? "flat" : r > 0 ? "up" : "down");
  const body = `${num.format(Math.abs(r))}${suffix}`;
  return d === "flat" ? body : `${d === "up" ? "+" : MINUS}${body}`;
}

/** "+1.14%", "−2.68%", "0.00%" (no sign when it rounds to zero). */
export function fmtPct(p: number): string {
  return signed(p, "%");
}

/**
 * "+24.75", "−88.75", "0.00". Pass the quote's `dir` so the sign follows the
 * percent change like the color does: a flat quote shows its point change
 * unsigned ("0.00%" never sits next to "+0.30"), and the magnitude is shown
 * under the sign that `dir` gives.
 */
export function fmtPoint(n: number, dir?: Dir): string {
  return signed(n, "", dir);
}

const whole = new Intl.NumberFormat("en-US", { maximumFractionDigits: 0 });

/**
 * A reported figure in dollars: "$115.84B", "$787M", "−$1.05B"; "1,158.44 亿", "7.87 亿", "9,500 万".
 * English is billions to 2 decimals from $1 billion, else whole millions; Chinese is 亿 to 2 decimals from 1 亿 ($100
 * million), else whole 万. Under $1 million both are whole dollars. The unit follows the rounded number, so nothing
 * reads "$1,000M" or "10,000 万". Chinese leaves the currency out: the table says it once, so three columns fit a phone.
 */
export function fmtUsd(n: number, lang: Lang): string {
  if (!Number.isFinite(n)) return DASH;
  const abs = Math.round(Math.abs(n));
  const sign = n < 0 && abs > 0 ? MINUS : "";
  if (lang === "zh") {
    if (abs < 1e6) return `${sign}${whole.format(abs)}`;
    const wan = Math.round(abs / 1e4);
    return wan < 1e4 ? `${sign}${whole.format(wan)} 万` : `${sign}${num.format(Math.round(abs / 1e6) / 100)} 亿`;
  }
  if (abs < 1e6) return `${sign}$${whole.format(abs)}`;
  const millions = Math.round(abs / 1e6);
  return millions < 1000 ? `${sign}$${whole.format(millions)}M` : `${sign}$${num.format(Math.round(abs / 1e7) / 100)}B`;
}

/** A per-share figure in dollars: "$2.70", "−$0.09"; in Chinese "2.70". */
export function fmtUsdPerShare(n: number, lang: Lang): string {
  if (!Number.isFinite(n)) return DASH;
  const r = round2(n);
  return `${r < 0 ? MINUS : ""}${lang === "zh" ? "" : "$"}${num.format(Math.abs(r))}`;
}

const tenth = new Intl.NumberFormat("en-US", { minimumFractionDigits: 1, maximumFractionDigits: 1 });

/**
 * The change from one reported figure to another, to 1 decimal: "+20.4%", "−0.7%", "0.0%". Null unless both are
 * above zero: a loss to a profit has no meaningful percentage.
 */
export function figureChange(from: number, to: number): { text: string; dir: Dir } | null {
  if (!(from > 0 && to > 0)) return null;
  const pct = (to / from - 1) * 100;
  const abs = Math.round(Math.abs(pct) * 10) / 10;
  if (!Number.isFinite(abs)) return null;
  const dir = abs === 0 ? "flat" : pct > 0 ? "up" : "down";
  return { text: `${dir === "up" ? "+" : dir === "down" ? MINUS : ""}${tenth.format(abs)}%`, dir };
}

/** Direction follows the percent change; flat when it rounds to 0.00 or is not finite. */
export function dirOf(changePct: number): Dir {
  if (!Number.isFinite(changePct)) return "flat";
  const r = round2(changePct);
  return r === 0 ? "flat" : r > 0 ? "up" : "down";
}
