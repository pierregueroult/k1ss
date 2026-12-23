import { Field, FieldDescription, FieldError, FieldLabel } from "@k1ss/components/field";
import { Input } from "@k1ss/components/input";
import { Switch } from "@k1ss/components/switch";
import { useId } from "react";

import { changeConnectionVariable, connectionSettings, databaseUrlPreview } from "../databases";
import type { Connection, ConnectionKey, Postgres } from "../schemas";

type Props = {
  connection: Connection;
  postgres: Postgres;
  /** Whether the source component has a Git source, needed for build variables. */
  buildable: boolean;
  error: string | null;
  onChange: (connection: Connection) => void;
};

const LABELS: Record<ConnectionKey, string> = {
  databaseUrl: "Connection URL",
  host: "Host",
  port: "Port",
  user: "User",
  password: "Password",
  database: "Database",
};

const VARIABLE = "^[A-Za-z_][A-Za-z_0-9]{0,127}$";

/** The variables a connection to a database injects into its source component. */
export function ConnectionVariables({ connection, postgres, buildable, error, onChange }: Props) {
  const id = useId();
  const settings = connectionSettings(connection);
  const preview = databaseUrlPreview(settings, postgres, connection.endpointId);

  return (
    <div className="flex flex-col gap-3 md:col-span-3">
      <h3 className="text-sm font-medium">Database variables</h3>
      <ul className="flex flex-col gap-3">
        {settings.map((setting) => {
          const field = `${id}-${setting.key}`;
          return (
            <li
              key={setting.key}
              className="flex flex-col gap-2 sm:flex-row sm:flex-wrap sm:items-center sm:gap-4"
            >
              <Field className="sm:w-64">
                <FieldLabel htmlFor={`${field}-name`}>{LABELS[setting.key]}</FieldLabel>
                <Input
                  id={`${field}-name`}
                  required
                  pattern={VARIABLE}
                  maxLength={128}
                  value={setting.name}
                  onChange={(event) =>
                    onChange(
                      changeConnectionVariable(connection, setting.key, {
                        name: event.target.value,
                      }),
                    )
                  }
                />
              </Field>
              <div className="flex flex-wrap items-center gap-4">
                <Field orientation="horizontal" className="w-auto">
                  <Switch
                    id={`${field}-enabled`}
                    checked={setting.enabled}
                    onCheckedChange={(checked) =>
                      onChange(
                        changeConnectionVariable(connection, setting.key, { enabled: checked }),
                      )
                    }
                  />
                  <FieldLabel htmlFor={`${field}-enabled`}>Enabled</FieldLabel>
                </Field>
                <Field orientation="horizontal" className="w-auto">
                  <Switch
                    id={`${field}-build`}
                    checked={setting.build}
                    disabled={!setting.enabled || (!buildable && !setting.build)}
                    onCheckedChange={(checked) =>
                      onChange(
                        changeConnectionVariable(connection, setting.key, { build: checked }),
                      )
                    }
                  />
                  <FieldLabel htmlFor={`${field}-build`}>Available at build</FieldLabel>
                </Field>
              </div>
            </li>
          );
        })}
      </ul>
      {!buildable && (
        <FieldDescription>
          Available at build needs a Git source on the source component.
        </FieldDescription>
      )}
      {preview && (
        <p className="text-muted-foreground min-w-0 text-xs break-all">
          <span className="font-mono">{preview}</span>
        </p>
      )}
      {error && <FieldError>{error}</FieldError>}
    </div>
  );
}
