import { useState } from "react";
import type { BenchmarkSummary, DatasetPreview, Equity } from "../types";
import { Empty } from "./common";
import { InteractiveChart } from "./InteractiveChart";
import type { ChartPoint } from "./InteractiveChart";

const number = (v: number, digits = 4) =>
  v.toLocaleString("en-US", {
    minimumFractionDigits: digits,
    maximumFractionDigits: digits,
  });
const signed = (v: number, digits = 4) =>
  `${v < 0 ? "−" : v > 0 ? "+" : ""}${number(Math.abs(v), digits)}`;
const signedPct = (fraction: number, digits = 2) =>
  `${fraction < 0 ? "−" : fraction > 0 ? "+" : ""}${number(Math.abs(fraction * 100), digits)}%`;
const dollars = (indexValue: number) =>
  `$${(indexValue * 10_000).toLocaleString("en-US", {
    minimumFractionDigits: 0,
    maximumFractionDigits: 0,
  })}`;
function change(value: number, base: number | undefined) {
  if (base == null || base === 0) return "Unavailable";
  return `${signed(value - base)} (${signed((value / base - 1) * 100, 2)}%)`;
}
export function EquityChart({
  equity,
  benchmark = null,
  title = "Equity",
}: {
  equity: Equity | null;
  benchmark?: BenchmarkSummary | null;
  title?: string;
}) {
  const [mode, setMode] = useState<"pct" | "dollars">("pct");
  if (!equity || !equity.dates.length)
    return <Empty>No equity curve was recorded for this variant.</Empty>;
  if (
    equity.gross.length !== equity.dates.length ||
    equity.net.length !== equity.dates.length ||
    equity.dates.some(
      (d, i) =>
        !Number.isFinite(Date.parse(d)) ||
        !Number.isFinite(equity.gross[i]) ||
        !Number.isFinite(equity.net[i]),
    )
  )
    return <Empty>The recorded equity curve is incomplete.</Empty>;
  const hasSpy =
    benchmark != null &&
    benchmark.equity.length === equity.dates.length &&
    benchmark.equity.every((v) => Number.isFinite(v));
  const allVals = hasSpy
    ? [...equity.gross, ...equity.net, ...benchmark!.equity]
    : [...equity.gross, ...equity.net];
  const pctRange = (Math.max(...allVals) - Math.min(...allVals)) * 100;
  const pctDigits = pctRange < 15 ? 1 : 0;
  const formatY =
    mode === "pct"
      ? (value: number) => {
          const pct = (value - 1) * 100;
          const rounded = Math.abs(pct) < (pctDigits ? 0.05 : 0.5) ? 0 : pct;
          return `${rounded < 0 ? "−" : rounded > 0 ? "+" : ""}${number(Math.abs(rounded), pctDigits)}%`;
        }
      : (value: number) => {
          const amount = value * 10_000;
          if (Math.abs(amount) >= 10_000) {
            return `$${(amount / 1_000).toFixed(1)}k`;
          }
          return dollars(value);
        };
  const lastIdx = equity.dates.length - 1;
  const lastGrossRet = equity.gross[lastIdx] - 1;
  const lastNetRet = equity.net[lastIdx] - 1;
  const lastSpyRet = hasSpy ? benchmark!.equity[lastIdx] - 1 : 0;
  const points: ChartPoint[] = equity.dates.map((date, i) => {
    const netCum = equity.net[i] - 1;
    const spyCum = hasSpy ? benchmark!.equity[i] - 1 : 0;
    return {
      time: Date.parse(date),
      date: date.slice(0, 10),
      label: date.slice(0, 10),
      values: hasSpy
        ? [equity.gross[i], equity.net[i], benchmark!.equity[i]]
        : [equity.gross[i], equity.net[i]],
      details: [
        ...(mode === "dollars"
          ? ([
              ["Net · $10k start", dollars(equity.net[i])],
              ...(hasSpy
                ? ([
                    [
                      `${benchmark!.symbol} · $10k start`,
                      dollars(benchmark!.equity[i]),
                    ],
                  ] as [string, string][])
                : []),
            ] as [string, string][])
          : []),
        ["Net cumulative", signedPct(netCum)],
        ...(hasSpy
          ? ([
              [`${benchmark!.symbol} cumulative`, signedPct(spyCum)],
              [`Net vs ${benchmark!.symbol}`, signedPct(netCum - spyCum)],
            ] as [string, string][])
          : []),
        ["Gross · index", number(equity.gross[i])],
        ["Net · index", number(equity.net[i])],
        ...(hasSpy
          ? ([
              [
                `${benchmark!.symbol} control · index`,
                number(benchmark!.equity[i]),
              ],
            ] as [string, string][])
          : []),
        ["Net from first point", change(equity.net[i], equity.net[0])],
        ["Net Δ previous point", change(equity.net[i], equity.net[i - 1])],
        ["Gross − net · index", number(equity.gross[i] - equity.net[i])],
      ],
    };
  });
  const controls = (
    <div className="chart-mode-toggle" role="group" aria-label="Equity display units">
      <button
        type="button"
        aria-pressed={mode === "pct"}
        onClick={() => setMode("pct")}
      >
        Return %
      </button>
      <button
        type="button"
        aria-pressed={mode === "dollars"}
        onClick={() => setMode("dollars")}
      >
        $10k
      </button>
    </div>
  );
  return (
    <InteractiveChart
      key={`${title}:${equity.dates[0]}:${equity.dates.at(-1)}:${hasSpy ? "spy" : "plain"}`}
      model={{
        title,
        kind: "equity",
        points,
        primary: 1,
        series: [
          {
            label: `gross (${signedPct(lastGrossRet, 1)})`,
            className: "line-gross",
          },
          {
            label: `net of 5 bps (${signedPct(lastNetRet, 1)})`,
            className: "line-net",
          },
          ...(hasSpy
            ? [
                {
                  label: `${benchmark!.symbol} buy & hold (${signedPct(lastSpyRet, 1)})`,
                  className: "line-benchmark",
                },
              ]
            : []),
        ],
        isEnd: equity.is_end,
        baseline: 1.0,
        formatY,
        controls,
        caption:
          mode === "pct"
            ? "Cumulative return (%) from start (0% = breakeven). Dashed vertical rule: IS/OOS boundary. HOLDOUT remains sealed."
            : "Hypothetical growth of $10,000 (illustrative index, not live account dollars). Dashed vertical rule: IS/OOS boundary. HOLDOUT remains sealed.",
      }}
    />
  );
}
export function DatasetChart({
  preview,
  title = "Dataset price",
}: {
  preview: DatasetPreview;
  title?: string;
}) {
  const rows = preview.rows.filter(
    (row) =>
      typeof row.close === "number" &&
      Number.isFinite(row.close) &&
      typeof row.timestamp === "string" &&
      Number.isFinite(Date.parse(row.timestamp)),
  );
  if (!rows.length)
    return <Empty>No visible price observations returned.</Empty>;
  const points: ChartPoint[] = rows.map((row, i) => ({
    time: Date.parse(String(row.timestamp)),
    date: String(row.timestamp).slice(0, 10),
    label: new Date(String(row.timestamp))
      .toISOString()
      .replace("T", " ")
      .replace(".000Z", " UTC"),
    values: [Number(row.close)],
    volume:
      typeof row.volume === "number" && Number.isFinite(row.volume)
        ? row.volume
        : undefined,
    details: [
      ["Close · USD", number(Number(row.close))],
      ["From first shown", change(Number(row.close), Number(rows[0].close))],
      [
        "Previous shown Δ",
        change(Number(row.close), i ? Number(rows[i - 1].close) : undefined),
      ],
      [
        "Volume",
        typeof row.volume === "number" && Number.isFinite(row.volume)
          ? `${number(row.volume, 0)} shares`
          : "Unavailable",
      ],
      [
        "Bar",
        row.is_filled === true
          ? "Locally filled"
          : row.is_filled === false
            ? "Provider observation"
            : "Provenance unavailable",
      ],
    ],
  }));
  const splits = preview.splits as Record<string, { end?: string }>;
  return (
    <InteractiveChart
      key={`${preview.dataset_id}:${preview.coverage.split}:${points[0].time}:${points.at(-1)!.time}`}
      model={{
        title,
        kind: "dataset",
        points,
        primary: 0,
        series: [{ label: "close · USD", className: "line-net" }],
        isEnd: splits.IS?.end ?? null,
        caption: `${preview.downsampled ? "Downsampled" : "Retained"} preview · ${points.length.toLocaleString()} observations. Deltas compare shown points. UTC bar labels. Volume in shares. HOLDOUT remains sealed.`,
      }}
    />
  );
}
