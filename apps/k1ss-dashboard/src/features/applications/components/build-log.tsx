import { useEffect, useLayoutEffect, useRef, useState } from "react";

import { RequestError } from "../../auth/components/forms";
import { buildsApi } from "../api";
import { LOG_POLL_MS, appendLog, nextLogRequest, type LogBuffer } from "../log-paging";

type Props = { applicationId: string; buildId: string };

/**
 * Follows the log of one build: reads it page by page from the controller and
 * polls every 2 s until the log is complete. Mount it again to start over, for
 * example after a retry.
 */
export function BuildLog({ applicationId, buildId }: Props) {
  const [buffer, setBuffer] = useState<LogBuffer>({ text: "", trimmed: false });
  const [complete, setComplete] = useState(false);
  const [error, setError] = useState<Error | null>(null);
  const view = useRef<HTMLPreElement>(null);
  const following = useRef(true);

  useEffect(() => {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;

    async function read(offset: number) {
      try {
        const page = await buildsApi.log(applicationId, buildId, offset, controller.signal);
        if (controller.signal.aborted) return;
        setError(null);
        if (page.text) setBuffer((current) => appendLog(current, page.text));
        const next = nextLogRequest(offset, page);
        if (!next) {
          setComplete(true);
          return;
        }
        timer = setTimeout(() => void read(next.offset), next.delay);
      } catch (cause) {
        if (controller.signal.aborted) return;
        const failure = cause instanceof Error ? cause : new Error("The build log is unavailable");
        setError(failure);
        // Only a lost connection is worth another try; the server refused otherwise.
        if (failure instanceof TypeError) timer = setTimeout(() => void read(offset), LOG_POLL_MS);
      }
    }

    void read(0);
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [applicationId, buildId]);

  useLayoutEffect(() => {
    const element = view.current;
    if (element && following.current) element.scrollTop = element.scrollHeight;
  }, [buffer]);

  return (
    <div className="grid min-w-0 gap-2">
      {buffer.trimmed && (
        <p className="text-muted-foreground text-xs">
          Showing the end of the log only. Earlier lines were dropped to save memory.
        </p>
      )}
      <pre
        ref={view}
        aria-label="Build log"
        tabIndex={0}
        onScroll={(event) => {
          const element = event.currentTarget;
          following.current = element.scrollHeight - element.scrollTop - element.clientHeight < 32;
        }}
        className="bg-muted text-foreground max-h-96 min-w-0 overflow-auto rounded-md p-3 font-mono text-xs break-all whitespace-pre-wrap"
      >
        {buffer.text || (complete ? "The log is empty." : "Waiting for output…")}
      </pre>
      <RequestError error={error} />
      <p role="status" className="text-muted-foreground text-xs">
        {complete ? "End of log." : "Following the log…"}
      </p>
    </div>
  );
}
