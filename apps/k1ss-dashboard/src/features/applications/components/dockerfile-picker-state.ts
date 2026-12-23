import type { Proposal } from "../../repositories/schemas";

/** A proposal being reviewed; `origin` is the detected Dockerfile, a stable key. */
export type Row = Proposal & { selected: boolean; origin: string };
export type Target = { repository: string; branch: string };

/**
 * The picker selection and the detection it ran. `rows` is null until the
 * user edits the detected proposals.
 */
export type PickerState = {
  repository: string;
  branch: string;
  target: Target | null;
  rows: Row[] | null;
};

export type PickerAction =
  | { type: "repository"; value: string }
  | { type: "branch"; value: string }
  | { type: "detect" }
  | { type: "rows"; rows: Row[] }
  | { type: "added" };

export const initialPicker: PickerState = { repository: "", branch: "", target: null, rows: null };

/** A new repository or branch forgets the detection, its proposals and its error. */
export function pickerReducer(state: PickerState, action: PickerAction): PickerState {
  switch (action.type) {
    case "repository":
      return { repository: action.value, branch: "", target: null, rows: null };
    case "branch":
      return { ...state, branch: action.value, target: null, rows: null };
    case "detect":
      return {
        ...state,
        target: { repository: state.repository, branch: state.branch },
        rows: null,
      };
    case "rows":
      return { ...state, rows: action.rows };
    case "added":
      return { ...state, target: null, rows: null };
  }
}

export function validRow({ name, context, dockerfile, port }: Row) {
  return (
    name.trim().length > 0 &&
    name.trim().length <= 128 &&
    context.trim().length > 0 &&
    dockerfile.trim().length > 0 &&
    (port === null || (Number.isInteger(port) && port >= 1 && port <= 65535))
  );
}
