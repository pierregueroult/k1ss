import { errorMessage } from "../auth/api";
import { ConfigurationError } from "./api";
import { configurationSchema, type Configuration } from "./schemas";

/**
 * The save error to show for the current draft. A client-side rule is checked
 * again on the draft, so the message goes once the user fixes the input; any
 * other error stays until the next edit.
 */
export function visibleSaveError(
  error: Error | null,
  draft: Configuration,
  edited: boolean,
): string | null {
  if (!error) return null;
  if (error instanceof ConfigurationError) {
    const parsed = configurationSchema.safeParse(draft);
    return parsed.success ? null : (parsed.error.issues[0]?.message ?? error.message);
  }
  return edited ? null : errorMessage(error);
}
