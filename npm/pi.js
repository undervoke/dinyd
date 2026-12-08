import * as path from "node:path";
import { EDIT_TOOLS, judge } from "./guard.js";

const HOST = "pi";

export default function dinydGuard(pi) {
  pi.on("tool_call", async (event, ctx) => {
    const tool = (event && event.toolName) || "unknown";
    if (!EDIT_TOOLS.has(tool.toLowerCase())) return;
    const args = (event && (event.args || event.input)) || {};
    const worktree = path.resolve((ctx && ctx.cwd) || process.cwd());
    const reason = judge(HOST, tool, args, worktree);
    if (reason) return { block: true, reason };
  });
}
