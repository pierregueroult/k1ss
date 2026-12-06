import { Field, FieldError, FieldLabel } from "@k1ss/components/field";
import { NativeSelect, NativeSelectOption } from "@k1ss/components/native-select";
import { useId } from "react";

import type { FleetSite } from "../schemas";

export function SiteField({
  sites,
  initial,
  error,
}: {
  sites: FleetSite[];
  initial?: string;
  error?: string;
}) {
  const id = useId();
  return (
    <Field data-invalid={Boolean(error)}>
      <FieldLabel htmlFor={id}>Site</FieldLabel>
      <NativeSelect
        id={id}
        name="siteId"
        defaultValue={initial ?? ""}
        required
        aria-invalid={Boolean(error)}
        aria-describedby={error ? `${id}-error` : undefined}
      >
        <NativeSelectOption value="" disabled>
          Select a site
        </NativeSelectOption>
        {sites.map((site) => (
          <NativeSelectOption key={site.id} value={site.id}>
            {site.name}
          </NativeSelectOption>
        ))}
      </NativeSelect>
      {error && <FieldError id={`${id}-error`}>{error}</FieldError>}
    </Field>
  );
}
