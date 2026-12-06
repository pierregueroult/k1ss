import { Card, CardContent, CardHeader, CardTitle } from "@k1ss/components/card";
import { NativeSelect, NativeSelectOption } from "@k1ss/components/native-select";
import { useState } from "react";

import { formatBytes, formatDuration, formatNumber, percent } from "../format";
import type { History, Range } from "../schemas";
import { MetricChart } from "./metric-chart";

const asPercent = (value: number) => `${formatNumber(value)}%`;
const asTemperature = (value: number) => `${formatNumber(value)} °C`;
const asRate = (value: number) => `${formatBytes(value)}/s`;

export function MetricPanels({ history, range }: { history: History; range: Range }) {
  const latest = history.at(-1);
  const [disk, setDisk] = useState("");
  const [sensor, setSensor] = useState("");
  const [network, setNetwork] = useState("");

  if (!latest)
    return (
      <p className="text-muted-foreground rounded-xl border p-6 text-sm">
        Waiting for the first sample from this machine.
      </p>
    );

  const { sample } = latest;
  const mounts = [
    ...new Set(history.flatMap(({ sample }) => sample.disks.map(({ mount }) => mount))),
  ];
  const sensors = [
    ...new Set(history.flatMap(({ sample }) => sample.temperatures.map(({ name }) => name))),
  ];
  const interfaces = [
    ...new Set(history.flatMap(({ sample }) => sample.network.map(({ name }) => name))),
  ];
  const mount = mounts.includes(disk) ? disk : mounts.includes("/") ? "/" : mounts[0];
  const temperature = sensors.includes(sensor) ? sensor : sensors[0];
  const nic = interfaces.includes(network)
    ? network
    : (interfaces.find((name) => name !== "k1ss0") ?? interfaces[0]);
  const latestDisk = sample.disks.find((disk) => disk.mount === mount);
  const latestTemperature = sample.temperatures.find((sensor) => sensor.name === temperature);
  const latestNetwork = sample.network.find((network) => network.name === nic);
  const wireguard = sample.wireguard;
  const props = { history, range };
  const system = sample.system;
  const fields = [
    ["Hostname", system.hostname],
    ["Operating system", system.os],
    ["Kernel", system.kernel],
    ["Architecture", system.architecture],
    ["CPU model", system.cpuModel],
    ["Logical CPUs", system.logicalCpus],
  ];

  return (
    <div className="grid gap-4">
      <p className="text-muted-foreground text-sm">
        Last sample {new Date(latest.recordedAt * 1000).toLocaleString()}
      </p>
      <div className="grid min-w-0 gap-4 lg:grid-cols-2 2xl:grid-cols-3">
        <MetricChart
          {...props}
          title="CPU"
          summary={sample.cpuPercent === null ? undefined : asPercent(sample.cpuPercent)}
          series={[{ key: "cpu", label: "CPU usage", read: (sample) => sample.cpuPercent }]}
          format={asPercent}
          domain={[0, 100]}
        />
        <MetricChart
          {...props}
          title="Memory"
          summary={
            sample.memoryTotal > 0
              ? `${formatBytes(sample.memoryUsed)} / ${formatBytes(sample.memoryTotal)}`
              : undefined
          }
          series={[
            {
              key: "ram",
              label: "Memory used",
              read: (sample) => percent(sample.memoryUsed, sample.memoryTotal),
            },
          ]}
          format={asPercent}
          domain={[0, 100]}
        />
        <MetricChart
          {...props}
          title="Disks"
          summary={
            latestDisk
              ? `${formatBytes(latestDisk.used)} / ${formatBytes(latestDisk.total)} · ${latestDisk.filesystem}`
              : undefined
          }
          series={[
            {
              key: "disk",
              label: "Capacity used",
              read: (sample) => {
                const disk = sample.disks.find((item) => item.mount === mount);
                return disk ? percent(disk.used, disk.total) : null;
              },
            },
          ]}
          format={asPercent}
          domain={[0, 100]}
          control={
            <MetricSelect label="Disk mount" value={mount} options={mounts} onChange={setDisk} />
          }
        />
        <MetricChart
          {...props}
          title="Temperatures"
          summary={latestTemperature ? asTemperature(latestTemperature.celsius) : undefined}
          series={[
            {
              key: "temp",
              label: "Temperature",
              read: (sample) =>
                sample.temperatures.find((item) => item.name === temperature)?.celsius ?? null,
            },
          ]}
          format={asTemperature}
          control={
            <MetricSelect
              label="Temperature sensor"
              value={temperature}
              options={sensors}
              onChange={setSensor}
            />
          }
        />
        <MetricChart
          {...props}
          title="Network"
          summary={
            latestNetwork?.receivedPerSecond != null && latestNetwork.sentPerSecond != null
              ? `↓ ${asRate(latestNetwork.receivedPerSecond)} · ↑ ${asRate(latestNetwork.sentPerSecond)}`
              : undefined
          }
          series={[
            {
              key: "rx",
              label: "Received",
              read: (sample) =>
                sample.network.find((item) => item.name === nic)?.receivedPerSecond ?? null,
            },
            {
              key: "tx",
              label: "Sent",
              read: (sample) =>
                sample.network.find((item) => item.name === nic)?.sentPerSecond ?? null,
            },
          ]}
          format={asRate}
          control={
            <MetricSelect
              label="Network interface"
              value={nic}
              options={interfaces}
              onChange={setNetwork}
            />
          }
        />
        <MetricChart
          {...props}
          title="WireGuard"
          summary={
            wireguard
              ? `${wireguard.peers} ${wireguard.peers === 1 ? "peer" : "peers"} · ${wireguard.latestHandshakeSecondsAgo === null ? "No handshake recorded" : `Last handshake ${formatDuration(wireguard.latestHandshakeSecondsAgo)} before sample`}`
              : undefined
          }
          series={[
            {
              key: "received",
              label: "Total received",
              read: (sample) => sample.wireguard?.received ?? null,
            },
            { key: "sent", label: "Total sent", read: (sample) => sample.wireguard?.sent ?? null },
          ]}
          format={formatBytes}
        />
        <MetricChart
          {...props}
          title="Uptime"
          summary={sample.uptimeSeconds === null ? undefined : formatDuration(sample.uptimeSeconds)}
          series={[{ key: "uptime", label: "Uptime", read: (sample) => sample.uptimeSeconds }]}
          format={formatDuration}
        />
        <MetricChart
          {...props}
          title="Load average"
          summary={sample.load?.map(formatNumber).join(" / ")}
          series={[
            { key: "loadOne", label: "1 min", read: (sample) => sample.load?.[0] ?? null },
            { key: "loadFive", label: "5 min", read: (sample) => sample.load?.[1] ?? null },
            { key: "loadFifteen", label: "15 min", read: (sample) => sample.load?.[2] ?? null },
          ]}
        />
        <Card className="min-w-0 lg:col-span-2 2xl:col-span-1">
          <CardHeader>
            <CardTitle>System information</CardTitle>
          </CardHeader>
          <CardContent>
            <dl className="grid grid-cols-[auto_minmax(0,1fr)] items-start gap-x-4 gap-y-3 text-sm sm:grid-cols-[auto_minmax(0,1fr)_auto_minmax(0,1fr)] 2xl:grid-cols-[auto_minmax(0,1fr)]">
              {fields.map(([label, value]) => (
                <div key={label} className="contents">
                  <dt className="text-muted-foreground">{label}</dt>
                  <dd className="wrap-anywhere">{value ?? "—"}</dd>
                </div>
              ))}
            </dl>
          </CardContent>
        </Card>
      </div>
    </div>
  );
}

function MetricSelect({
  label,
  value,
  options,
  onChange,
}: {
  label: string;
  value?: string;
  options: string[];
  onChange: (value: string) => void;
}) {
  if (options.length < 2) return null;
  return (
    <NativeSelect
      aria-label={label}
      size="sm"
      className="max-w-40"
      value={value}
      onChange={(event) => onChange(event.target.value)}
    >
      {options.map((option) => (
        <NativeSelectOption key={option} value={option}>
          {option}
        </NativeSelectOption>
      ))}
    </NativeSelect>
  );
}
