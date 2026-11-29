// A stand-in for Herdr's "herdr" module, for running store.js under Node: its exec runs the program for real (the
// fake agentferry in dev/fake-bin, through execFile: no shell), with each machine's own AF_FAKE_DIR, the way
// herdr-core would run it on that machine.
import { execFile } from "node:child_process";

export const world = { dirs: {}, shared: {}, notes: [], agents: [], spaces: [], machines: [], calls: [], path: "", screens: {} };

function runProgram(cmd, args = [], opts = {}) {
  const machine = opts.on ?? "";
  world.calls.push({ machine, cmd, args });
  return new Promise((resolve, reject) => {
    execFile(cmd, args, { env: { PATH: world.path, HOME: "/nonexistent", AF_FAKE_DIR: world.dirs[machine] }, timeout: opts.timeout ?? 30000 }, (err, stdout, stderr) => {
      if (err && typeof err.code !== "number") return reject(new Error(`cannot start ${cmd}: ${err.message}`));
      resolve({ code: err ? err.code : 0, stdout, stderr });
    });
  });
}
export { runProgram as exec };

export const hc = async (args) => {
  world.calls.push({ machine: "", cmd: "hc", args });
  if (args[0] === "machine") return { code: 0, stdout: JSON.stringify({ machines: world.machines }), stderr: "" };
  if (args[0] === "read") return { code: 0, stdout: world.screens[args[1]] ?? "", stderr: "" };
  return { code: 1, stdout: "", stderr: "unsupported" };
};
export const agents = () => world.agents;
export const spaces = () => world.spaces;
export const machines = () => world.machines.map((m) => ({ name: m.name, layout: "ready" }));
export const shared = (k) => world.shared[k];
export const setShared = (k, v) => { world.shared[k] = v; };
export const notify = (n) => { world.notes.push(n); return "n"; };
export const checking = () => false;
