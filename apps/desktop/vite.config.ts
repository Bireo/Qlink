import fs from "node:fs";
import path from "node:path";
import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import JavaScriptObfuscator from "javascript-obfuscator";

const SECURITY_SENSITIVE_MODULES = [
  /src[/\\]utils[/\\]antiDebug\.ts$/,
  /src[/\\]utils[/\\]security\.ts$/,
  /src[/\\]api[/\\]hub\.ts$/,
];

function qlinkSecurityBuildPlugin(): Plugin {
  let outDir = "dist";
  return {
    name: "qlink-security-build-hardening",
    apply: "build",
    enforce: "post",
    configResolved(config) {
      outDir = path.resolve(config.root, config.build.outDir);
    },
    transform(code, id) {
      const cleanId = id.split("?")[0];
      if (!SECURITY_SENSITIVE_MODULES.some((re) => re.test(cleanId))) {
        return null;
      }
      const obfuscated = JavaScriptObfuscator.obfuscate(code, {
        compact: true,
        controlFlowFlattening: true,
        controlFlowFlatteningThreshold: 0.4,
        deadCodeInjection: false,
        debugProtection: false, // Handled by disable-devtool with ?ddtk= bypass
        disableConsoleOutput: true,
        identifierNamesGenerator: "hexadecimal",
        renameGlobals: false,
        selfDefending: false,
        simplify: true,
        splitStrings: true,
        splitStringsChunkLength: 10,
        stringArray: true,
        stringArrayCallsTransform: true,
        stringArrayEncoding: ["base64"],
        stringArrayIndexShift: true,
        stringArrayRotate: true,
        stringArrayShuffle: true,
        stringArrayThreshold: 0.75,
        target: "browser",
      });
      return {
        code: obfuscated.getObfuscatedCode(),
        map: null,
      };
    },
    closeBundle() {
      // Production gate: fail build if any .map file leaked into dist/
      const stack = [outDir];
      while (stack.length > 0) {
        const dir = stack.pop()!;
        if (!fs.existsSync(dir)) continue;
        for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
          const full = path.join(dir, entry.name);
          if (entry.isDirectory()) {
            stack.push(full);
          } else if (entry.name.endsWith(".map")) {
            throw new Error(`Security gate violation: SourceMap leaked in production bundle: ${full}`);
          }
        }
      }
    },
  };
}

// Validate Rollup's actual import graph. A static re-export can otherwise
// silently bring a whole route back into the startup or settings bundle.
function verifyPanelChunks(): Plugin {
  return {
    name: "qlink-check-panel-chunks",
    apply: "build",
    generateBundle(_, bundle) {
      const chunks = Object.values(bundle).filter(chunk => chunk.type === "chunk");
      const panels = ["FileTransferView", "SettingsView", "AccountSecurityView"].map(name => {
        const item = chunks.find(chunk => chunk.facadeModuleId?.split("\\").join("/").endsWith("/" + name + ".tsx"));
        if (!item?.isDynamicEntry) this.error(name + " must load on demand");
        return item.fileName;
      });
      for (const root of chunks.filter(item => item.isEntry || panels.includes(item.fileName))) {
        const visited = new Set<string>([root.fileName]);
        const dependencies = [...root.imports];
        for (const file of dependencies) {
          if (visited.has(file)) continue;
          if (panels.includes(file)) this.error(root.name + " eagerly imports " + file);
          visited.add(file);
          const target = bundle[file];
          if (target?.type === "chunk") dependencies.push(...target.imports);
        }
      }
    },
  };
}

export default defineConfig({
  plugins: [react(), qlinkSecurityBuildPlugin(), verifyPanelChunks()],
  clearScreen: false,
  build: {
    sourcemap: false,
    minify: "terser",
    terserOptions: {
      compress: {
        drop_console: true,
        drop_debugger: true,
        dead_code: true,
        passes: 2,
      },
      mangle: {
        toplevel: true,
      },
      format: {
        comments: false,
      },
    },
  },
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      ignored: ["**/src-tauri/**"],
    },
  },
});
