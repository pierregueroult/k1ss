import { Card, CardContent, CardHeader, CardTitle } from "@k1ss/components/card";
import { ChartContainer, ChartTooltip, ChartTooltipContent } from "@k1ss/components/chart";
import type { ChartConfig } from "@k1ss/components/chart";
import type { ReactNode } from "react";
import { CartesianGrid, Line, LineChart, XAxis, YAxis } from "recharts";

import { formatNumber } from "../format";
import { rangeSeconds } from "../schemas";
import type { History, Range, Sample } from "../schemas";

export type Series = {
  key: string;
  label: string;
  read: (sample: Sample) => number | null;
};

type Point = { time: number; [key: string]: number | null };
const colors = ["var(--chart-3)", "var(--chart-1)", "var(--chart-5)"];
const patterns = [undefined, "5 3", "2 3"];

export function MetricChart({
  title,
  summary,
  history,
  range,
  series,
  format = formatNumber,
  domain,
  control,
}: {
  title: string;
  summary?: string;
  history: History;
  range: Range;
  series: Series[];
  format?: (value: number) => string;
  domain?: [number, number];
  control?: ReactNode;
}) {
  const configuration: ChartConfig = {};
  series.forEach((item, index) => {
    configuration[item.key] = { label: item.label, color: colors[index] };
  });
  const gap = Math.max(30, Math.ceil(rangeSeconds[range] / 240)) * 2.5;
  const data: Point[] = [];
  let previous: number | undefined;
  let hasValues = false;
  let valuePoints = 0;

  for (const { recordedAt, sample } of history) {
    if (previous !== undefined && recordedAt - previous > gap) {
      data.push({ time: previous + 1 });
    }
    const point: Point = { time: recordedAt };
    let hasPoint = false;
    for (const item of series) {
      point[item.key] = item.read(sample);
      hasPoint ||= point[item.key] !== null;
    }
    hasValues ||= hasPoint;
    if (hasPoint) valuePoints += 1;
    data.push(point);
    previous = recordedAt;
  }

  const firstTime = history[0]?.recordedAt ?? 0;
  const lastTime = history.at(-1)?.recordedAt ?? firstTime;
  const span = lastTime - firstTime;
  const tickCount = Math.min(history.length, 4);
  const ticks = Array.from(
    { length: tickCount },
    (_, index) =>
      history[Math.round((index * (history.length - 1)) / Math.max(tickCount - 1, 1))].recordedAt,
  );

  return (
    <Card className="min-w-0">
      <CardHeader className="flex flex-row flex-wrap items-start justify-between gap-2">
        <div className="grid gap-1">
          <CardTitle>{title}</CardTitle>
          {summary && <p className="text-muted-foreground text-sm">{summary}</p>}
        </div>
        {control}
      </CardHeader>
      <CardContent>
        {hasValues ? (
          <ChartContainer
            config={configuration}
            className="aspect-auto h-48 w-full"
            aria-label={`${title} history`}
          >
            <LineChart data={data} margin={{ left: 0, right: 8 }} accessibilityLayer>
              <CartesianGrid vertical={false} />
              <XAxis
                dataKey="time"
                type="number"
                domain={[firstTime, span > 0 ? lastTime : firstTime + 1]}
                ticks={ticks}
                minTickGap={20}
                tickFormatter={(value: number) => timeLabel(value, span)}
                axisLine={false}
                tickLine={false}
              />
              <YAxis
                width={72}
                domain={domain}
                ticks={domain ? [0, 25, 50, 75, 100] : undefined}
                tickCount={4}
                tickFormatter={format}
                axisLine={false}
                tickLine={false}
              />
              <ChartTooltip
                content={
                  <ChartTooltipContent
                    labelFormatter={(_, payload) => {
                      const time = payload[0]?.payload?.time;
                      return typeof time === "number"
                        ? new Date(time * 1000).toLocaleString()
                        : undefined;
                    }}
                    formatter={(value, name) => (
                      <div className="flex w-full items-center justify-between gap-3">
                        <span>{name}</span>
                        <span className="font-mono">{format(Number(value))}</span>
                      </div>
                    )}
                  />
                }
              />
              {series.map((item, index) => (
                <Line
                  key={item.key}
                  dataKey={item.key}
                  name={item.label}
                  stroke={`var(--color-${item.key})`}
                  strokeDasharray={patterns[index]}
                  strokeWidth={2}
                  dot={valuePoints < 5 ? { r: 2 } : false}
                  isAnimationActive={false}
                />
              ))}
            </LineChart>
          </ChartContainer>
        ) : (
          <p className="text-muted-foreground grid h-48 place-items-center text-sm">
            No readings in this period.
          </p>
        )}
        {series.length > 1 && (
          <ul className="text-muted-foreground flex flex-wrap gap-3 pt-2 text-xs">
            {series.map((item, index) => (
              <li key={item.key} className="flex items-center gap-1.5">
                <svg aria-hidden="true" width="16" height="8" viewBox="0 0 16 8">
                  <line
                    x1="0"
                    x2="16"
                    y1="4"
                    y2="4"
                    stroke={colors[index]}
                    strokeWidth="2"
                    strokeDasharray={patterns[index]}
                  />
                </svg>
                {item.label}
              </li>
            ))}
          </ul>
        )}
      </CardContent>
    </Card>
  );
}

function timeLabel(seconds: number, span: number) {
  const date = new Date(seconds * 1000);
  if (span >= 2 * 86400) return date.toLocaleDateString([], { month: "short", day: "numeric" });
  return date.toLocaleTimeString([], {
    hour: "numeric",
    minute: "2-digit",
    second: span < 180 ? "2-digit" : undefined,
  });
}
