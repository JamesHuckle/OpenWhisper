// Lets a test import the website's .ts and .tsx files as Next builds them:
// "@/" and extensionless imports resolve, JSX is compiled, "react" is
// fake-react.mjs, and stylesheets and Google fonts are empty stand-ins. Import
// this before any component.
import { existsSync, readFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { fileURLToPath } from "node:url";
import ts from "typescript";

const site = new URL("../", import.meta.url);
const GOOGLE_FONTS = "data:text/javascript,export const Inter = () => ({ variable: 'inter' });";
const STYLESHEET = "data:text/javascript,";

registerHooks({
  resolve(specifier, context, nextResolve) {
    const parent = context.parentURL ?? "";
    if (!/\.tsx?$/.test(parent) || parent.includes("/node_modules/")) return nextResolve(specifier, context);
    if (specifier === "next/font/google") return { url: GOOGLE_FONTS, shortCircuit: true };
    if (specifier.endsWith(".css")) return { url: STYLESHEET, shortCircuit: true };
    if (specifier === "react") return nextResolve(new URL("fake-react.mjs", import.meta.url).href, context);
    if (/^(@\/|\.)/.test(specifier)) {
      const base = specifier.startsWith("@/") ? new URL(specifier.slice(2), site) : new URL(specifier, parent);
      const file = ["", ".tsx", ".ts"].map((ext) => new URL(base.href + ext)).find((url) => existsSync(url));
      if (file) return nextResolve(file.href, context);
    }
    return nextResolve(specifier, context);
  },
  load(url, context, nextLoad) {
    if (!/\.tsx?$/.test(url)) return nextLoad(url, context);
    const { outputText } = ts.transpileModule(readFileSync(fileURLToPath(url), "utf8"), {
      compilerOptions: {
        module: ts.ModuleKind.ESNext,
        target: ts.ScriptTarget.ES2022,
        jsx: ts.JsxEmit.ReactJSX,
      },
    });
    return { format: "module", source: outputText, shortCircuit: true };
  },
});
