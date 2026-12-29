import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import { DatasetChart, EquityChart } from "../src/components/Charts";

it("does not invent an equity curve when execution produced none", () => {
  render(<EquityChart equity={null} />);
  expect(
    screen.getByText("No equity curve was recorded for this variant."),
  ).toBeVisible();
  expect(document.querySelector("svg")).toBeNull();
});
it("seals the holdout region and draws prices only from returned visible observations", () => {
  render(
    <DatasetChart
      preview={{
        dataset_id: "data",
        rows: [
          { timestamp: "2020-01-01", close: 10, volume: 2 },
          { timestamp: "2020-01-02", close: 20, volume: 3 },
        ],
        splits: { IS: { end: "2020-01-01" }, HOLDOUT: { start: "2020-01-03" } },
        coverage: { split: "visible" },
        gaps: [],
        total_gaps: 0,
        holdout_sealed: true,
        downsampled: false,
      }}
    />,
  );
  expect(screen.getByText(/HOLDOUT remains sealed/)).toBeVisible();
  const chart = screen.getByRole("slider", { name: "Dataset price chart" });
  fireEvent.keyDown(chart, { key: "End" });
  expect(screen.getByRole("status")).toHaveTextContent("2020-01-02");
  expect(screen.getByRole("status")).toHaveTextContent("20.0000");
  expect(screen.getByRole("status")).not.toHaveTextContent("2020-01-03");
});
it("renders distinct series classes and legend entries for gross, net, and benchmark", () => {
  const { container } = render(
    <EquityChart
      equity={{
        dates: ["2024-01-02", "2024-01-03", "2024-01-04"],
        gross: [1.0, 1.02, 1.04],
        net: [1.0, 1.015, 1.03],
        is_end: "2024-01-03",
        oos_end: "2024-01-04",
      }}
      benchmark={{
        symbol: "SPY",
        equity: [1.0, 1.01, 1.025],
        is_sharpe: 0.9,
        oos_sharpe: 0.8,
        total_return: 0.025,
      }}
    />,
  );
  const paths = [...container.querySelectorAll("svg path")].map((el) =>
    el.getAttribute("class"),
  );
  expect(paths).toEqual(["line-gross", "line-benchmark", "line-net"]);
  expect(container.querySelector(".chart-legend .gross")).toHaveTextContent(
    "gross",
  );
  expect(container.querySelector(".chart-legend .net")).toHaveTextContent(
    "net of 5 bps",
  );
  expect(
    container.querySelector(".chart-legend .benchmark"),
  ).toHaveTextContent("SPY buy & hold (+2.5%)");
  expect(container.querySelector(".chart-legend .gross")).toHaveTextContent(
    "gross (+4.0%)",
  );
  expect(container.querySelector(".chart-legend .net")).toHaveTextContent(
    "net of 5 bps (+3.0%)",
  );
  expect(container.querySelector(".baseline-zero")).not.toBeNull();
});
it("defaults equity y-axis to cumulative return % with SPY spread tooltip and toggles to $10k", () => {
  const { container } = render(
    <EquityChart
      equity={{
        dates: ["2024-01-02", "2024-01-03", "2024-01-04"],
        gross: [1.0, 1.5, 2.5],
        net: [1.0, 1.4, 2.2],
        is_end: "2024-01-03",
        oos_end: "2024-01-04",
      }}
      benchmark={{
        symbol: "SPY",
        equity: [1.0, 1.2, 1.8],
        is_sharpe: 0.9,
        oos_sharpe: 0.8,
        total_return: 0.8,
      }}
    />,
  );
  const yTexts = () =>
    [...container.querySelectorAll("svg text")]
      .filter((el) => el.getAttribute("text-anchor") === "end")
      .map((el) => el.textContent ?? "");
  expect(yTexts().some((t) => t.endsWith("%"))).toBe(true);

  const chart = screen.getByRole("slider", { name: "Equity chart" });
  fireEvent.keyDown(chart, { key: "End" });
  const detail = screen.getByRole("status");
  expect(detail).toHaveTextContent("Net cumulative");
  expect(detail).toHaveTextContent("+120.00%");
  expect(detail).toHaveTextContent("SPY cumulative");
  expect(detail).toHaveTextContent("+80.00%");
  expect(detail).toHaveTextContent("Net vs SPY");
  expect(detail).toHaveTextContent("+40.00%");

  fireEvent.click(screen.getByRole("button", { name: "$10k" }));
  expect(yTexts().some((t) => t.startsWith("$"))).toBe(true);
  expect(screen.getByRole("status")).toHaveTextContent("$22,000");
  expect(screen.getByText(/Hypothetical growth of \$10,000/)).toBeVisible();
});
