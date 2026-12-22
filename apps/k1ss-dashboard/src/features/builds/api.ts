import { queryOptions } from "@tanstack/react-query";

import { request } from "../auth/api";
import { buildSettingsSchema, type BuildSettings } from "./schemas";

export const buildSettingsQuery = (sessionId: string) =>
  queryOptions({
    queryKey: ["builds", sessionId, "settings"],
    queryFn: ({ signal }) => request("/builds/settings", buildSettingsSchema, { signal }),
  });

export const buildSettingsApi = {
  update: (settings: BuildSettings) =>
    request("/builds/settings", buildSettingsSchema, {
      method: "PATCH",
      body: buildSettingsSchema.parse(settings),
    }),
};
