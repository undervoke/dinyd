import assert from "node:assert/strict";
import { copyFileSync, cpSync, mkdirSync, writeFileSync } from "node:fs";
import * as path from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const [root, binary, scratch] = process.argv.slice(2);

// Lay out the shipped scripts as an installed package beside its platform
// package, so the adapter finds its binary as it does in a host, without an SDK.
const scope = path.join(scratch, "node_modules", "@undervoke");
const platform = `dinyd-${process.platform}-${process.arch}`;
mkdirSync(path.join(scope, "dinyd"), { recursive: true });
mkdirSync(path.join(scope, platform));
writeFileSync(path.join(scope, "dinyd", "package.json"), JSON.stringify({ type: "module" }));
writeFileSync(path.join(scope, platform, "package.json"), "{}");
copyFileSync(binary, path.join(scope, platform, path.basename(binary)));
cpSync(fileURLToPath(new URL("../npm/", import.meta.url)), path.join(scope, "dinyd"), { recursive: true });
const { default: adapter } = await import(pathToFileURL(path.join(scope, "dinyd", "opencode.js")).href);

for (const duplicateExists of [false, true]) {
  test(`nested session with duplicate directory ${duplicateExists ? "present" : "absent"}`, async () => {
    const subpath = duplicateExists ? "app-existing" : "app-missing";
    const directory = path.join(root, subpath);
    mkdirSync(directory);
    if (duplicateExists) mkdirSync(path.join(directory, subpath));
    const document = "outside\n<!-- dinyd-lock -->\nprotected\n<!-- /dinyd-lock -->\n";
    writeFileSync(path.join(directory, "doc.md"), document);
    let before;
    await adapter.setup({
      location: { directory: root },
      session: { get: async () => ({ location: { directory }, subpath }) },
      tool: { hook: async (_event, handler) => { before = handler; } },
    });
    const edit = (oldText) => before({
      tool: "apply_patch",
      sessionID: "nested-session",
      input: {
        patchText: `*** Begin Patch\n*** Update File: doc.md\n@@\n-${oldText}\n+changed\n*** End Patch`,
      },
    });
    await assert.rejects(() => edit("protected"), {
      message: "doc.md: locked section. Leave it unchanged.",
    });
    await edit("outside");
  });
}
