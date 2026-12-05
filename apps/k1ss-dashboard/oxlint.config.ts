import reactConfig from "@k1ss/oxc-config/react";
import { defineConfig } from "oxlint";

export default defineConfig({
  ...reactConfig,
  ignorePatterns: ["src/routeTree.gen.ts"],
  overrides: [
    {
      files: ["src/routes/*.tsx", "src/routes/**/*.tsx"],
      rules: {
        "react/only-export-components": "off",
      },
    },
  ],
});
