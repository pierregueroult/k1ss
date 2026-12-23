import { describe, expect, it } from "vitest";

import {
  initialPicker,
  pickerReducer,
  validRow,
  type PickerState,
} from "./dockerfile-picker-state";

const row = {
  name: "web",
  context: ".",
  dockerfile: "apps/web/Dockerfile",
  port: 3000,
  selected: true,
  origin: "apps/web/Dockerfile",
};

function detected(): PickerState {
  const chosen = pickerReducer(
    pickerReducer(initialPicker, { type: "repository", value: "vaulnaire" }),
    { type: "branch", value: "main" },
  );
  return pickerReducer(pickerReducer(chosen, { type: "detect" }), { type: "rows", rows: [row] });
}

describe("pickerReducer", () => {
  it("detects on the selected repository and branch", () => {
    expect(detected().target).toEqual({ repository: "vaulnaire", branch: "main" });
  });

  it("forgets the detection when the branch changes", () => {
    const state = pickerReducer(detected(), { type: "branch", value: "develop" });
    expect(state).toMatchObject({ branch: "develop", target: null, rows: null });
  });

  it("forgets the detection and the branch when the repository changes", () => {
    const state = pickerReducer(detected(), { type: "repository", value: "marnegrise" });
    expect(state).toMatchObject({ repository: "marnegrise", branch: "", target: null, rows: null });
  });
});

describe("validRow", () => {
  it("needs a port from 1 to 65535 or none", () => {
    expect(validRow(row)).toBe(true);
    expect(validRow({ ...row, port: null })).toBe(true);
    expect(validRow({ ...row, port: 70000 })).toBe(false);
    expect(validRow({ ...row, port: Number.NaN })).toBe(false);
  });
});
