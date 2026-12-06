import { defineConfig } from "oxlint";

import baseConfig from "./base.ts";

export default defineConfig({
  ...baseConfig,
  plugins: [...baseConfig.plugins, "react"],
  rules: {
    "react/rules-of-hooks": "error",
    "react/only-export-components": ["warn", { allowConstantExport: true }],
  },
});
