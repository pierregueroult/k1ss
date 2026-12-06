const number = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });

export function formatNumber(value: number) {
  return number.format(value);
}

export function formatBytes(value: number) {
  const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
  const unit = Math.min(
    units.length - 1,
    Math.max(0, Math.floor(Math.log(Math.max(value, 1)) / Math.log(1024))),
  );
  return `${formatNumber(value / 1024 ** unit)} ${units[unit]}`;
}

export function formatDuration(seconds: number) {
  if (seconds < 60) return `${Math.floor(seconds)}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 86400)
    return `${Math.floor(seconds / 3600)}h ${Math.floor((seconds % 3600) / 60)}m`;
  return `${Math.floor(seconds / 86400)}d ${Math.floor((seconds % 86400) / 3600)}h`;
}

export function percent(used: number, total: number) {
  return total > 0 ? (100 * used) / total : null;
}
