import js from "@eslint/js";
import globals from "globals";

export default [
  {
    ignores: [
      "node_modules/",
      "target/",
      "apps/bb-ui/target/",
      "apps/bb-ui/gen/",
      "apps/bb-ui/web/dist/",
      ".claude/",
      ".agents/",
      ".codex/",
    ],
  },
  js.configs.recommended,
  {
    languageOptions: {
      ecmaVersion: "latest",
      sourceType: "module",
      globals: { ...globals.node, ...globals.es2024 },
    },
    rules: {
      "no-unused-vars": [
        "error",
        { argsIgnorePattern: "^_", varsIgnorePattern: "^_", caughtErrors: "none", ignoreRestSiblings: true },
      ],
      // Stripping ANSI escapes and control characters is deliberate.
      "no-control-regex": "off",
      // `catch {}` is how best-effort calls are written here.
      "no-empty": ["error", { allowEmptyCatch: true }],
    },
  },
];
