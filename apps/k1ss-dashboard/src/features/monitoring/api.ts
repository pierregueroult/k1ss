import { queryOptions } from "@tanstack/react-query";

import { request } from "../auth/api";
import { historySchema } from "./schemas";
import type { Range } from "./schemas";

export const historyQuery = (sessionId: string, nodeId: string, range: Range) =>
  queryOptions({
    queryKey: ["monitoring", sessionId, nodeId, range],
    queryFn: ({ signal }) =>
      request(
        `/monitoring/nodes/${encodeURIComponent(nodeId)}/history?range=${range}`,
        historySchema,
        { signal },
      ),
    gcTime: 0,
    refetchInterval: 30_000,
  });
