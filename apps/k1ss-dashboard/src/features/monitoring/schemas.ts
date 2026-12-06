import { z } from "zod";

export const ranges = ["1h", "6h", "24h", "7d"] as const;
export const rangeSchema = z.enum(ranges);
export type Range = z.infer<typeof rangeSchema>;

export const rangeSeconds: Record<Range, number> = {
  "1h": 3600,
  "6h": 21600,
  "24h": 86400,
  "7d": 604800,
};

const count = z.number().int().nonnegative();
const optionalReading = z.number().nonnegative().nullable();
const sampleSchema = z.object({
  cpuPercent: z.number().min(0).max(100).nullable(),
  memoryUsed: count,
  memoryTotal: count,
  disks: z.array(
    z.object({ mount: z.string(), filesystem: z.string(), used: count, total: count }),
  ),
  temperatures: z.array(z.object({ name: z.string(), celsius: z.number() })),
  network: z.array(
    z.object({
      name: z.string(),
      receivedPerSecond: optionalReading,
      sentPerSecond: optionalReading,
    }),
  ),
  wireguard: z
    .object({
      peers: count,
      received: count,
      sent: count,
      latestHandshakeSecondsAgo: count.nullable(),
    })
    .nullable(),
  uptimeSeconds: count.nullable(),
  load: z
    .tuple([z.number().nonnegative(), z.number().nonnegative(), z.number().nonnegative()])
    .nullable(),
  system: z.object({
    hostname: z.string().nullable(),
    os: z.string().nullable(),
    kernel: z.string().nullable(),
    architecture: z.string(),
    cpuModel: z.string().nullable(),
    logicalCpus: count,
  }),
});

export const historySchema = z.array(z.object({ recordedAt: count, sample: sampleSchema }));
export type History = z.infer<typeof historySchema>;
export type Sample = z.infer<typeof sampleSchema>;
