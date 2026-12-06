import { Button } from "@k1ss/components/button";
import { Spinner } from "@k1ss/components/spinner";

import { RequestError } from "./forms";

export function SessionStatus({
  error,
  fetching,
  retry,
}: {
  error: Error | null;
  fetching: boolean;
  retry: () => void;
}) {
  if (!error) {
    return (
      <main className="grid min-h-svh place-items-center">
        <p role="status" className="text-muted-foreground flex items-center gap-2 text-sm">
          <Spinner /> Checking your session…
        </p>
      </main>
    );
  }

  return (
    <main className="grid min-h-svh place-items-center px-5">
      <section className="grid w-full max-w-sm gap-4">
        <h1 className="text-xl font-semibold">Could not load your session</h1>
        <RequestError error={error} />
        <Button type="button" onClick={retry} disabled={fetching}>
          Try again
        </Button>
      </section>
    </main>
  );
}
