#!/usr/bin/env node
// Spike driver: HOME must be an existing, private directory; argv[2] is the
// extracted gentle-pi scripts directory. This does not run shell setup.
import { lstat, realpath } from "node:fs/promises";
import { isAbsolute, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const report = (step, result) => console.log(JSON.stringify({ step, ...result }));
let step = "validate";
try {
  const home = process.env.HOME;
  const scripts = process.argv[2];
  if (!home || !isAbsolute(home) || !scripts || !isAbsolute(scripts)) throw new Error("HOME and scripts directory must be absolute");
  const stat = await lstat(home);
  if (!stat.isDirectory() || (stat.mode & 0o777) !== 0o700 || stat.uid !== process.getuid()) throw new Error("HOME must be an owned 0700 directory");
  if (await realpath(home) !== resolve(home)) throw new Error("HOME must not contain symlinks");
  const env = { HOME: home, PATH: process.env.PATH ?? "/usr/bin:/bin" };
  const platform = process.platform;
  const arch = process.arch;
  const ops = await import(pathToFileURL(join(scripts, "bundled-install.mjs")).href);
  report(step, { status: "done" });
  step = "claimPrefix";
  const layout = ops.claimPrefix({ platform, env, home });
  report(step, { status: "done", root: layout.root });
  step = "ensureRuntime";
  const runtime = await ops.ensureRuntime({ layout, platform, arch, engram: true, env });
  report(step, { status: "done" });
  step = "readDistribution";
  const base = "https://github.com/Gentleman-Programming/gentle-shell/releases/download/v5.3.0/";
  const read = async (name) => {
    const response = await fetch(base + name);
    if (!response.ok) throw new Error(`${name}: HTTP ${response.status}`);
    return response.text();
  };
  const distribution = ops.readDistribution(await read(ops.DISTRIBUTION_ASSETS.distribution), await read(ops.DISTRIBUTION_ASSETS.lockfile));
  report(step, { status: "done", manifest: distribution.manifest });
  step = "installVersion";
  const { id } = await ops.installVersion({ layout, manifest: distribution.manifest, lockfile: distribution.lockfile, platform, env, go: runtime.go });
  report(step, { status: "done", id });
  step = "activateVersion";
  ops.activateVersion(layout, id);
  report(step, { status: "done" });
  step = "ensureLauncher";
  ops.ensureLauncher(layout);
  report(step, { status: "done", launcher: layout.launcher });
} catch (error) {
  report(step, { status: "failed", error: String(error?.message ?? error) });
  process.exitCode = 1;
}
