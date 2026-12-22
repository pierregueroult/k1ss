import { z } from "zod";

function bounded(min: number, max: number, message: string) {
  return z.number(message).int(message).min(min, message).max(max, message);
}

export const buildSettingsSchema = z.object({
  maxSourceMib: bounded(16, 8192, "The source archive limit must be between 16 and 8192 MiB"),
  timeoutMinutes: bounded(1, 240, "The build timeout must be between 1 and 240 minutes"),
  concurrency: bounded(1, 8, "The build concurrency must be between 1 and 8"),
});

export type BuildSettings = z.output<typeof buildSettingsSchema>;
