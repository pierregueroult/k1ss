import { createFileRoute } from "@tanstack/react-router";

import { BuildLimits } from "../../features/builds/components/build-limits";

export const Route = createFileRoute("/_authenticated/settings")({
  component: SettingsPage,
});

function SettingsPage() {
  return (
    <section className="grid min-w-0 gap-6 px-4 pb-8 sm:px-6">
      <h1 className="text-2xl font-semibold tracking-tight">Settings</h1>
      <div className="grid min-w-0 items-start gap-6 xl:grid-cols-2">
        <BuildLimits />
      </div>
    </section>
  );
}
