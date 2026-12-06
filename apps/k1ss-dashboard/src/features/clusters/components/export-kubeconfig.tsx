import { Button } from "@k1ss/components/button";
import { useMutation } from "@tanstack/react-query";

import { RequestError } from "../../auth/components/forms";
import { useCheckSession } from "../../auth/hooks/identity";
import { clustersApi } from "../api";

export function ExportKubeconfig({ clusterId }: { clusterId: string }) {
  const checkSession = useCheckSession();
  const mutation = useMutation({
    mutationFn: async () => {
      const { kubeconfig } = await clustersApi.export(clusterId);
      const url = URL.createObjectURL(new Blob([kubeconfig], { type: "application/json" }));
      const link = document.createElement("a");
      link.href = url;
      link.download = `k1ss-${clusterId}.kubeconfig`;
      link.click();
      window.setTimeout(() => URL.revokeObjectURL(url), 1000);
    },
    onError: checkSession,
    gcTime: 0,
  });

  return (
    <div className="grid justify-items-start gap-2">
      <Button
        type="button"
        variant="outline"
        size="sm"
        disabled={mutation.isPending}
        onClick={() => mutation.mutate()}
      >
        {mutation.isPending ? "Preparing kubeconfig…" : "Export read-only kubeconfig"}
      </Button>
      <RequestError error={mutation.error} />
    </div>
  );
}
