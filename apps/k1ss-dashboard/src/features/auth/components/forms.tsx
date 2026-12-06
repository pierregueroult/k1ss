import { Alert, AlertDescription } from "@k1ss/components/alert";
import { Field, FieldError, FieldLabel } from "@k1ss/components/field";
import { Input } from "@k1ss/components/input";
import { useId } from "react";
import type { ComponentProps } from "react";

import { errorMessage } from "../api";

export function TextField({
  label,
  error,
  ...props
}: ComponentProps<typeof Input> & { label: string; error?: string }) {
  const id = useId();
  return (
    <Field data-invalid={Boolean(error)}>
      <FieldLabel htmlFor={id}>{label}</FieldLabel>
      <Input
        {...props}
        id={id}
        className="h-10 text-sm md:text-sm"
        aria-invalid={Boolean(error)}
        aria-describedby={error ? `${id}-error` : undefined}
      />
      {error && <FieldError id={`${id}-error`}>{error}</FieldError>}
    </Field>
  );
}

export function RequestError({ error }: { error: Error | null }) {
  if (!error) return null;
  return (
    <Alert variant="destructive" role="alert">
      <AlertDescription>{errorMessage(error)}</AlertDescription>
    </Alert>
  );
}
