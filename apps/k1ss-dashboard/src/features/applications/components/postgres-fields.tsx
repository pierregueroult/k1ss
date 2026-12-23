import { Badge } from "@k1ss/components/badge";
import { Field, FieldDescription, FieldError, FieldLabel } from "@k1ss/components/field";
import { Input } from "@k1ss/components/input";
import { NativeSelect, NativeSelectOption } from "@k1ss/components/native-select";
import { useId } from "react";

import { POSTGRES_VERSIONS, type Component, type Postgres, type Volume } from "../schemas";

type Props = {
  component: Component & { postgres: Postgres };
  /** A saved database keeps its version, names and password. */
  saved: boolean;
  /** The volume mounted on the data directory, if any. */
  volume: Volume | undefined;
  /** The name of the password secret, once the server created it. */
  secretName: string | undefined;
  error: string | null;
  onChange: (component: Component) => void;
  onVolumeChange: (volume: Volume) => void;
};

const IDENTIFIER = "^[a-z_][a-z0-9_]{0,62}$";

export function PostgresFields({
  component,
  saved,
  volume,
  secretName,
  error,
  onChange,
  onVolumeChange,
}: Props) {
  const id = useId();
  const { postgres } = component;

  function change(value: Partial<Postgres>) {
    onChange({ ...component, postgres: { ...postgres, ...value } });
  }

  return (
    <div className="flex flex-col gap-3 md:col-span-5">
      <div className="flex flex-wrap items-center gap-2">
        <Badge variant="secondary">PostgreSQL {postgres.version}</Badge>
        {saved && (
          <span className="text-muted-foreground text-xs">
            Version, database and user are fixed once saved.
          </span>
        )}
      </div>
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 md:grid-cols-4">
        <Field>
          <FieldLabel htmlFor={`${id}-version`}>Version</FieldLabel>
          <NativeSelect
            id={`${id}-version`}
            className="w-full"
            value={String(postgres.version)}
            disabled={saved}
            onChange={(event) => change({ version: Number(event.target.value) })}
          >
            {POSTGRES_VERSIONS.map((version) => (
              <NativeSelectOption key={version} value={version}>
                {version}
              </NativeSelectOption>
            ))}
          </NativeSelect>
        </Field>
        <Field>
          <FieldLabel htmlFor={`${id}-database`}>Database</FieldLabel>
          <Input
            id={`${id}-database`}
            required
            pattern={IDENTIFIER}
            maxLength={63}
            readOnly={saved}
            value={postgres.database}
            onChange={(event) => change({ database: event.target.value })}
          />
        </Field>
        <Field>
          <FieldLabel htmlFor={`${id}-user`}>User</FieldLabel>
          <Input
            id={`${id}-user`}
            required
            pattern={IDENTIFIER}
            maxLength={63}
            readOnly={saved}
            value={postgres.user}
            onChange={(event) => change({ user: event.target.value })}
          />
        </Field>
        <Field>
          <FieldLabel htmlFor={`${id}-size`}>Volume size (MiB)</FieldLabel>
          <Input
            id={`${id}-size`}
            type="number"
            min={1}
            max={1048576}
            required={Boolean(volume)}
            disabled={!volume}
            value={volume && !Number.isNaN(volume.sizeMib) ? String(volume.sizeMib) : ""}
            onChange={(event) =>
              volume && onVolumeChange({ ...volume, sizeMib: event.target.valueAsNumber })
            }
          />
        </Field>
      </div>
      <FieldDescription>
        Lowercase letters, digits and _ for the database and user.{" "}
        {secretName
          ? `Password stored in the secret ${secretName}.`
          : "The password is generated on save and stored as an application secret."}
      </FieldDescription>
      {error && <FieldError>{error}</FieldError>}
    </div>
  );
}
