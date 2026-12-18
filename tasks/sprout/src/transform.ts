import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { transformSync, type PresetItem } from "@babel/core";

export type Lowerer = "babel" | "oxc";
export type JsxRuntimeMode = "automatic" | "classic";

export interface TransformCodeOptions {
  lowerer?: Lowerer;
  jsxRuntime?: JsxRuntimeMode;
}

interface OxcTransformError {
  message: string;
  codeframe?: string | null;
}

interface OxcTransformResult {
  code: string;
  errors: Array<OxcTransformError>;
}

interface OxcTransformBinding {
  transformSync: (
    filename: string,
    sourceText: string,
    options?: Record<string, unknown>,
  ) => OxcTransformResult;
}

const require = createRequire(import.meta.url);
const root = resolve(import.meta.dirname, "../../..");

const babelPresets: PresetItem[] = [
  [
    require.resolve("@babel/preset-typescript"),
    { ignoreExtensions: true, onlyRemoveTypeImports: true },
  ],
  [require.resolve("@babel/preset-react"), { runtime: "classic", throwIfNamespace: false }],
];

const macroPlugins = [
  require.resolve("babel-plugin-fbt"),
  require.resolve("babel-plugin-fbt-runtime"),
  require.resolve("babel-plugin-idx"),
];

const cjsPlugin = require.resolve("@babel/plugin-transform-modules-commonjs");

const babelPlugins = [...macroPlugins, cjsPlugin];

let cachedOxcBinding: OxcTransformBinding | null = null;
let cachedOxcLibraryPath: string | null = null;

function nativeLibraryFilename(): string {
  switch (process.platform) {
    case "darwin":
      return "liboxc_transform_napi.dylib";
    case "win32":
      return "oxc_transform_napi.dll";
    default:
      return "liboxc_transform_napi.so";
  }
}

function resolveCargoTargetDir(): string {
  return process.env.CARGO_TARGET_DIR
    ? resolve(root, process.env.CARGO_TARGET_DIR)
    : resolve(root, "target");
}

function findExistingOxcTransformerPath(): string | null {
  const override = process.env.NAPI_RS_NATIVE_LIBRARY_PATH;
  if (override && existsSync(override)) {
    return override;
  }
  const filename = nativeLibraryFilename();
  const targetDir = resolveCargoTargetDir();
  const candidates = [
    resolve(targetDir, "coverage", filename),
    resolve(targetDir, "release", filename),
    resolve(targetDir, "debug", filename),
  ];
  for (const candidate of candidates) {
    if (existsSync(candidate)) {
      return candidate;
    }
  }
  return null;
}

interface CargoArtifactMessage {
  reason?: string;
  target?: { name?: string };
  filenames?: Array<string>;
}

function parseBuiltCdylibPath(stdout: string, filename: string): string | null {
  for (const line of stdout.split("\n")) {
    if (!line.startsWith("{")) continue;
    let parsed: CargoArtifactMessage;
    try {
      parsed = JSON.parse(line) as CargoArtifactMessage;
    } catch {
      continue;
    }
    if (parsed.reason !== "compiler-artifact" || parsed.target?.name !== "oxc_transform_napi") {
      continue;
    }
    const match = parsed.filenames?.find((p) => p.endsWith(filename));
    if (match) return match;
  }
  return null;
}

/**
 * Builds the workspace `oxc_transform_napi` cdylib inside Cargo's target directory
 * (`coverage` profile) without touching tracked files or lockfiles so edits to
 * `crates/oxc_transformer` are always reflected. Call once in the main thread
 * before spawning workers so Cargo builds stay serialized; workers reuse the
 * resolved path directly.
 */
export function ensureOxcTransformer(): string {
  const override = process.env.NAPI_RS_NATIVE_LIBRARY_PATH;
  if (override && existsSync(override)) {
    cachedOxcLibraryPath = override;
    return override;
  }
  if (cachedOxcLibraryPath !== null && existsSync(cachedOxcLibraryPath)) {
    return cachedOxcLibraryPath;
  }
  const build = spawnSync(
    "cargo",
    [
      "build",
      "--quiet",
      "-p",
      "oxc_transform_napi",
      "--profile",
      "coverage",
      "--message-format=json-render-diagnostics",
    ],
    {
      cwd: root,
      encoding: "utf8",
    },
  );
  if (build.stderr) process.stderr.write(build.stderr);
  if (build.error) throw build.error;
  if (build.status !== 0) {
    throw new Error(`Failed to build oxc_transform_napi (exit code ${build.status})`);
  }
  const filename = nativeLibraryFilename();
  const built =
    parseBuiltCdylibPath(build.stdout ?? "", filename)
    ?? resolve(resolveCargoTargetDir(), "coverage", filename);
  if (!existsSync(built)) {
    throw new Error(`Expected oxc_transform_napi binary at ${built}`);
  }
  cachedOxcLibraryPath = built;
  process.env.NAPI_RS_NATIVE_LIBRARY_PATH = built;
  return built;
}

function loadOxcTransformer(): OxcTransformBinding {
  if (cachedOxcBinding !== null) return cachedOxcBinding;
  const libraryPath = findExistingOxcTransformerPath() ?? ensureOxcTransformer();
  const mod = { exports: {} as Partial<OxcTransformBinding> };
  process.dlopen(mod, libraryPath);
  if (typeof mod.exports.transformSync !== "function") {
    throw new Error(`Loaded ${libraryPath}, but transformSync export is missing`);
  }
  cachedOxcBinding = mod.exports as OxcTransformBinding;
  return cachedOxcBinding;
}

function needsBabelMacroPrepass(source: string): boolean {
  return /\b(?:fbt|fbs|idx)\b/.test(source);
}

function lowerWithOxc(source: string, path: string, jsxRuntime: JsxRuntimeMode): string {
  const firstLine = source.split("\n", 1)[0] ?? "";
  const isScript = firstLine.includes("@script");

  // Expand Meta's non-standard fbt/idx Babel macros only when referenced, keeping
  // all TypeScript and standard JSX syntax intact for oxc_transformer.
  let input = source;
  if (needsBabelMacroPrepass(source)) {
    const pre = transformSync(source, {
      filename: path,
      presets: [],
      plugins: macroPlugins,
      parserOpts: {
        sourceType: isScript ? "script" : "module",
        plugins: ["typescript", "jsx"],
      },
      configFile: false,
      babelrc: false,
    });
    if (pre?.code == null) {
      throw new Error("Macro prepass emitted no code");
    }
    input = pre.code;
  }

  const oxc = loadOxcTransformer();
  // `@script` fixtures execute without ESM imports, so classic JSX matches script mode.
  const effectiveRuntime: JsxRuntimeMode = isScript ? "classic" : jsxRuntime;
  const oxcResult = oxc.transformSync(path, input, {
    lang: "tsx",
    sourceType: isScript ? "script" : "module",
    jsx: {
      runtime: effectiveRuntime,
      throwIfNamespace: false,
    },
    typescript: {
      onlyRemoveTypeImports: true,
      allowNamespaces: true,
    },
  });
  if (oxcResult.errors.length > 0) {
    const detail = oxcResult.errors
      .map((err) => (err.codeframe ? `${err.message}\n${err.codeframe}` : err.message))
      .join("\n");
    throw new Error(`oxc_transformer failed on ${path}:\n${detail}`);
  }

  if (isScript) {
    return oxcResult.code;
  }

  // Convert pure JS ESM output from oxc_transformer to CommonJS for Sprout's evaluator.
  // No TypeScript or React presets are enabled here.
  const cjs = transformSync(oxcResult.code, {
    filename: path,
    presets: [],
    plugins: [cjsPlugin],
    configFile: false,
    babelrc: false,
  });
  if (cjs?.code == null) {
    throw new Error("CommonJS module transform emitted no code");
  }
  return cjs.code;
}

export function evaluatorCode(
  source: string,
  path: string,
  options: TransformCodeOptions = {},
): string {
  const { lowerer = "babel", jsxRuntime = "automatic" } = options;
  if (lowerer === "oxc") {
    return lowerWithOxc(source, path, jsxRuntime);
  }
  const result = transformSync(source, {
    filename: path,
    presets: babelPresets,
    plugins: babelPlugins,
    configFile: false,
    babelrc: false,
  });
  if (result?.code == null) throw new Error("Evaluator transform emitted no code");
  return result.code;
}
