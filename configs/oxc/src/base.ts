import { defineConfig, type OxlintConfig } from "oxlint";

const baseConfig = {
  plugins: ["typescript", "oxc"],
} satisfies OxlintConfig;

export default defineConfig(baseConfig);
