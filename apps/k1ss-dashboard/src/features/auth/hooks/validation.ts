import { useState } from "react";
import type { z } from "zod";

type Errors = Partial<Record<string, string>>;

export function useValidation() {
  const [errors, setErrors] = useState<Errors>({});

  function validate<Output>(schema: z.ZodType<Output>, values: unknown) {
    const result = schema.safeParse(values);
    if (result.success) {
      setErrors({});
      return result.data;
    }
    const fields: Errors = {};
    for (const issue of result.error.issues) {
      const field = String(issue.path[0] ?? "");
      fields[field] ??= issue.message;
    }
    setErrors(fields);
  }

  return { errors, validate };
}

export function formText(form: FormData, name: string) {
  return String(form.get(name) ?? "");
}
