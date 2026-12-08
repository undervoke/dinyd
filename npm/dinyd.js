#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { executable } from "./binary.js";

let exe;
try {
  exe = executable();
} catch (error) {
  console.error(`dinyd: ${error.message}`);
  process.exit(1);
}

const result = spawnSync(exe, process.argv.slice(2), { stdio: "inherit" });
if (result.error) {
  console.error(`dinyd: cannot run ${exe}: ${result.error.message}`);
  process.exit(1);
}
// A run killed by a signal has no status and must not read as success.
process.exit(result.status ?? 1);
