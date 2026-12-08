# Installation and project versions

One native executable keeps runtime selection and commands on the same release lifecycle.
The Git root's `.dinyd-version` pins the project's behavior across clones and worktrees.
A Git root `package.json` depending on the npm package pins it instead, so a JavaScript project's dependency install supplies the runtime without a PATH installation; init removes `.dinyd-version` there so dispatch cannot divert from the package manager's version.
`update` changes the invoked installation; an explicit `init --version` changes the project pin and its matching host settings.
A cached runtime keeps its version identity, so it is not a self-update destination.
Cache identity includes the platform as well as the version, because native and Rosetta installations can coexist in one account.
Development execution must exercise the local build rather than delegate to the project's pinned release.

Init preserves an existing pin during ordinary setup, so a fresh clone does not acquire an unrelated version change.
The selected version owns both the pin and the host bindings; resolving `latest` once keeps them aligned.
Runtime acquisition and settings validation precede project writes, so installed hooks have a prepared runtime.
Init asks which [agent hosts](lock.md#host-boundary)<!-- dinyd: #supported-hosts d1:ea68c870627ba8be --> to configure, defaulting to existing DinyD registrations rather than inferring consent from other agent settings.
Unattended setup preserves that selection; a first unattended setup records only the pin.
Installed DinyD registrations are the host record, and init replaces or removes only the settings it owns.
OpenCode and Pi settings reference [the npm package](distribution.md) rather than holding guard code.
That reference names the selected version, or the installed package under a `package.json` pin so the package manager stays the only version source.
Command bindings become active in a host that can resolve `dinyd` on PATH, or the package manager under a `package.json` pin, and has completed its required restart and trust steps.
A package reference becomes active once the host has also installed the package; until then that host runs no guard.
The consuming project owns Git-hook and CI wiring.

Guard runtime selection follows the session's worktree: a host may run its hook in the main checkout while the agent edits another worktree. <!-- dinyd: npm/opencode.js#sessionWorktree s1:ca1d00e530dd77c4 -->
One selected project runtime judges the whole tool call, including a patch that touches several files.
Guard startup uses an installed runtime and denies missing setup with an init instruction, keeping downloads outside the pre-execution path.
[Distribution](distribution.md) owns bootstrap and binary acquisition; [document operations](apply-digest.md) own evidence changes.

@import "installation.mermaid"
