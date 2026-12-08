// npm installs only the optional dependency whose os/cpu match this machine.
import { realpathSync } from "node:fs";
import { createRequire } from "node:module";
import * as path from "node:path";
import { fileURLToPath } from "node:url";

// Resolve from real locations: pnpm links the package out of a store
// directory where the platform package is a sibling.
const own = realpathSync(fileURLToPath(import.meta.url));

// A worktree's own installation decides the version under a package.json
// pin, wherever the host loaded the adapter from.
function installation(worktree) {
  try {
    const require = createRequire(path.join(worktree, "package.json"));
    return realpathSync(require.resolve("@undervoke/dinyd/package.json"));
  } catch {
    return own;
  }
}

export function executable(worktree) {
  const platform = `${process.platform}-${process.arch}`;
  const require = createRequire(worktree ? installation(worktree) : own);
  let manifest;
  try {
    manifest = require.resolve(`@undervoke/dinyd-${platform}/package.json`);
  } catch {
    throw new Error(`no prebuilt binary for ${platform}; @undervoke/dinyd-${platform} is not installed`);
  }
  return path.join(path.dirname(manifest), process.platform === "win32" ? "dinyd.exe" : "dinyd");
}
