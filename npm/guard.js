// Shared by the plugin adapters: lock policy runs in this package's native binary.
import { spawnSync } from "node:child_process";
import { executable } from "./binary.js";

export const EDIT_TOOLS = new Set(["edit", "write", "apply_patch"]);
const UNAVAILABLE = "dinyd guard unavailable; run dinyd init.";

// Null allows the call; a string denies it with that reason.
export function judge(host, tool, args, worktree) {
  let exe;
  try {
    exe = executable(worktree);
  } catch (error) {
    return `dinyd guard unavailable: ${error.message}`;
  }
  const payload = JSON.stringify({ tool: String(tool || "unknown"), args: args || {}, worktree }) + "\n";
  let run;
  try {
    run = spawnSync(exe, ["guard", "--host", host], {
      input: payload,
      encoding: "utf8",
      cwd: worktree,
      timeout: 30000,
    });
  } catch {
    return UNAVAILABLE;
  }
  if (run.error) return UNAVAILABLE;
  let verdict = null;
  try {
    verdict = JSON.parse(String(run.stdout || "").trim());
  } catch {
    verdict = null;
  }
  if (verdict && verdict.block === true) {
    return typeof verdict.reason === "string" && verdict.reason ? verdict.reason : UNAVAILABLE;
  }
  if (run.status !== 0) return UNAVAILABLE;
  if (verdict && verdict.block === false) return null;
  return UNAVAILABLE;
}
