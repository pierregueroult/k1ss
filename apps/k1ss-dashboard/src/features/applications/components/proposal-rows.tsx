import { Checkbox } from "@k1ss/components/checkbox";
import { Field, FieldLabel } from "@k1ss/components/field";
import { Input } from "@k1ss/components/input";

import { validRow, type Row } from "./dockerfile-picker-state";

type Props = {
  id: string;
  rows: Row[];
  onChange: (index: number, row: Partial<Row>) => void;
};

/**
 * The detected proposals. Their inputs have no form owner (`form=""`): the
 * picker sits inside the application form, and Enter in a row must not save
 * the application nor a bad value in a row block its validation. The rows are
 * checked by `validRow` instead.
 */
export function ProposalRows({ id, rows, onChange }: Props) {
  return (
    <ul className="flex flex-col gap-3">
      {rows.map((row, index) => {
        const field = `${id}-${index}`;
        const invalid = row.selected && !validRow(row);
        return (
          <li
            key={row.origin}
            className="grid grid-cols-1 gap-3 rounded-lg border p-3 md:grid-cols-5 md:items-end"
          >
            <Field orientation="horizontal" className="items-center gap-2">
              <Checkbox
                id={`${field}-selected`}
                form=""
                checked={row.selected}
                onCheckedChange={(checked) => onChange(index, { selected: checked === true })}
              />
              <FieldLabel htmlFor={`${field}-selected`} className="min-w-0 break-all">
                {row.origin}
              </FieldLabel>
            </Field>
            <Field>
              <FieldLabel htmlFor={`${field}-name`}>Name</FieldLabel>
              <Input
                id={`${field}-name`}
                form=""
                value={row.name}
                aria-invalid={invalid && (!row.name.trim() || row.name.trim().length > 128)}
                onChange={(event) => onChange(index, { name: event.target.value })}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor={`${field}-context`}>Context</FieldLabel>
              <Input
                id={`${field}-context`}
                form=""
                value={row.context}
                aria-invalid={invalid && !row.context.trim()}
                onChange={(event) => onChange(index, { context: event.target.value })}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor={`${field}-dockerfile`}>Dockerfile</FieldLabel>
              <Input
                id={`${field}-dockerfile`}
                form=""
                value={row.dockerfile}
                aria-invalid={invalid && !row.dockerfile.trim()}
                onChange={(event) => onChange(index, { dockerfile: event.target.value })}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor={`${field}-port`}>Port</FieldLabel>
              <Input
                id={`${field}-port`}
                form=""
                type="number"
                inputMode="numeric"
                placeholder="None"
                value={row.port === null || Number.isNaN(row.port) ? "" : String(row.port)}
                aria-invalid={
                  invalid &&
                  row.port !== null &&
                  !(Number.isInteger(row.port) && row.port >= 1 && row.port <= 65535)
                }
                onChange={(event) =>
                  onChange(index, {
                    port: event.target.value === "" ? null : event.target.valueAsNumber,
                  })
                }
              />
            </Field>
          </li>
        );
      })}
    </ul>
  );
}
