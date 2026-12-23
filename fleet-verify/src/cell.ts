import { existsSync, mkdirSync, readFileSync, rmSync } from "node:fs";
import type { Config } from "./config";
import { type ExecOptions, exec } from "./exec";
import type { Cell } from "./jobs";

const NAME = /^factory-cell-(\d+)-[0-9a-f]{12}$/;
const RUN_ID = /^[0-9a-f-]{36}$/;
const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));
const onNode = async (config: Config, script: string, options?: ExecOptions) =>
  (await exec("ssh", ["-o", "BatchMode=yes", config.cell.node, script], options)).toString().trim();

/** SSH access to one Cell, with a key made for this run only. No other machine trusts that key. */
export class CellShell {
  readonly args: string[];
  constructor(config: Config, vmid: number, private readonly keyDir: string) {
    const ip = `${config.cell.ipPrefix}${config.cell.ipBase + vmid - config.cell.vmidMin}`;
    this.args = [
      ...["-i", `${keyDir}/id`, "-J", config.cell.jump],
      ...["-o", "IdentitiesOnly=yes", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=15"],
      ...["-o", "ForwardAgent=no", "-o", "ClearAllForwardings=yes"],
      ...["-o", `UserKnownHostsFile=${keyDir}/known_hosts`, "-o", "StrictHostKeyChecking=accept-new"],
      `agent@${ip}`,
    ];
  }
  run(script: string, options?: ExecOptions): Promise<Buffer> {
    return exec("ssh", [...this.args, script], options);
  }
  /** Drops the pinned host key. A Cell makes new host keys during its first boot, so an early one is wrong later. */
  forgetHost(): void {
    rmSync(`${this.keyDir}/known_hosts`, { force: true });
  }
  /** Copies a Cell folder here. The files are untrusted data and are never executed. */
  async pull(remoteDir: string, localDir: string): Promise<void> {
    mkdirSync(localDir, { recursive: true });
    const tar = await this.run(`tar -C ${remoteDir} -cf - .`, { timeoutMs: 300_000 });
    await exec("tar", ["-xf", "-", "-C", localDir, "--no-same-owner"], { input: tar });
  }
}

/**
 * Runs a node command that excludes every other one of the same run. A creation goes on when the service dies, so
 * cleanup must wait for it. `-o` keeps the lock out of the Cell's own process, which outlives the creation.
 */
const locked = (runId: string, script: string) => `flock -o -w 330 /run/lock/fleet-verify-${runId} bash -c ${quote(script)}`;
const stageOf = (runId: string) => `/root/fleet-verify-${runId}`;
const closed = (runId: string) => `/run/lock/fleet-verify-${runId}.closed`;
const quote = (text: string) => `'${text.replace(/'/g, "'\\''")}'`;

/**
 * Closes the run for creation, then returns the Cell that carries its id, or undefined when there is surely none. It
 * waits for a creation that is still going, and one that starts later refuses. A failed read throws. The creation
 * script writes the file searched here before it starts the Cell, so a Cell without it has never run.
 */
export async function findCell(config: Config, runId: string): Promise<Cell | undefined> {
  if (!RUN_ID.test(runId)) throw new Error("Not a run id.");
  const listed = await onNode(
    config,
    locked(runId, `touch ${closed(runId)} && rm -rf ${stageOf(runId)} && { grep -rlF --include='factory-cell-*-user.yaml' '"run_id": "${runId}"' /var/lib/vz/snippets; [ $? -le 1 ]; }`),
    { timeoutMs: 360_000 },
  );
  const name = /([^/]*)-user\.yaml$/m.exec(listed)?.[1] ?? "";
  const vmid = Number(NAME.exec(name)?.[1]);
  return vmid ? { vmid, name, stopped: false } : undefined;
}

/** Clones a Cell with the homelab's own script, which writes the firewall before the first boot. */
export async function createCell(config: Config, runId: string, keyDir: string, found: (cell: Cell) => void): Promise<CellShell> {
  if (!RUN_ID.test(runId)) throw new Error("Not a run id.");
  mkdirSync(keyDir, { recursive: true, mode: 0o700 });
  await exec("ssh-keygen", ["-q", "-t", "ed25519", "-N", "", "-C", "fleet-verify", "-f", `${keyDir}/id`]);
  const used = JSON.parse(await onNode(config, "pvesh get /cluster/resources --type vm --output-format json")) as { vmid: number }[];
  const taken = new Set(used.map((vm) => vm.vmid));
  let vmid = config.cell.vmidMin;
  while (taken.has(vmid)) vmid += 1;
  if (vmid > config.cell.vmidMax) throw new Error("Every Cell slot is taken. A person must destroy a stopped Cell first.");

  const stage = stageOf(runId);
  const files = await exec("git", [
    ...["-C", config.cell.scripts, "archive", "origin/main"],
    ...["proxmox/factory-cells", "proxmox/firewall", "proxmox-templates/factory-cell/cloud-init"],
  ]);
  try {
    await onNode(config, `mkdir -m 700 ${stage} && tar -xf - -C ${stage}`, { input: files });
    await onNode(config, `cat > ${stage}/run.pub`, { input: readFileSync(`${keyDir}/id.pub`) });
    // The output goes to a file on the node. With a pipe, the script would die half way when this service dies, and
    // leave a guest that no one knows.
    const log = `${stage}/create.log`;
    await onNode(
      config,
      locked(
        runId,
        `test ! -e ${closed(runId)} && bash ${stage}/proxmox/factory-cells/cell-lifecycle.sh create --apply --vmid ${vmid} --run-id ${runId} --arm-id fleet-verify --arm-pubkey ${stage}/run.pub --memory ${config.cell.memoryMib} --disk ${config.cell.diskGib} >${log} 2>&1 </dev/null || { tail -5 ${log} >&2; exit 1; }`,
      ),
      { timeoutMs: 300_000 },
    );
  } finally {
    const cell = await findCell(config, runId);
    if (cell) found(cell);
  }

  const shell = new CellShell(config, vmid, keyDir);
  for (let attempt = 0; ; attempt += 1) {
    try {
      await shell.run(`cloud-init status --wait >/dev/null; grep -qF '"run_id": "${runId}"' /etc/factory-cell/metadata.json`, { timeoutMs: 180_000 });
      break;
    } catch (error) {
      if (attempt >= 30) throw error;
      shell.forgetHost();
      await sleep(5_000);
    }
  }
  await proveIsolated(config, vmid, shell);
  return shell;
}

/** Prints the number of every target that accepts a connection, then a last line that shows the script ran to its end. */
export const probeScript = (targets: readonly string[]) =>
  [...targets.map((target, index) => `if timeout 4 bash -c '</dev/tcp/${target.replace(":", "/")}' 2>/dev/null; then echo ${index}; fi`), "echo probed"].join("; ");

/** True only when exactly these targets answered. Any other output, such as a login message, proves nothing. */
export const probeSays = (output: Buffer | string, open: readonly number[]) => output.toString().trimEnd() === [...open, "probed"].join("\n");

/**
 * Untrusted code only enters a Cell whose firewall is on and that cannot reach private services which are up right
 * now. The control host connects to each one first, because a service that is down also refuses a connection.
 */
async function proveIsolated(config: Config, vmid: number, shell: CellShell): Promise<void> {
  await onNode(
    config,
    `grep -q '^enable: 1' /etc/pve/firewall/${vmid}.fw && grep -q '^policy_in: DROP' /etc/pve/firewall/${vmid}.fw && grep -q '^OUT DROP ' /etc/pve/firewall/${vmid}.fw && qm config ${vmid} | grep -q '^net0:.*firewall=1'`,
  );
  const targets = config.cell.liveTargets;
  if (!targets.length) throw new Error("The config names no live private service to test the isolation with.");
  const script = probeScript(targets);
  // One lost packet must not end a run, so the control host gets three tries. The Cell gets one, and all must fail.
  let up = false;
  for (let attempt = 0; attempt < 3 && !up; attempt += 1)
    up = probeSays(await exec("ssh", ["-o", "BatchMode=yes", config.cell.jump, script]), targets.map((_, index) => index));
  if (!up) throw new Error("A private test service did not answer, so the Cell's isolation cannot be proven.");
  if (!probeSays(await shell.run(script), [])) throw new Error("The Cell did not prove that it is cut off from the private network. No code was sent to it.");
  await shell.run("curl -sS -o /dev/null -m 20 https://registry.npmjs.org/");
}

/**
 * Turns the Cell off from the inside, with the key that only this Cell trusts, so another guest in the same slot can
 * never be stopped by mistake. Without that key it touches nothing: the homelab's expiry job stops the Cell, and a
 * person destroys it.
 */
export async function stopCell(config: Config, cell: Cell, keyDir: string): Promise<Cell> {
  if (!NAME.test(cell.name)) throw new Error("Not a Factory Cell name.");
  const named = `[ "$(sed '/^\\[/,$d' /etc/pve/qemu-server/${cell.vmid}.conf | grep '^name:')" = 'name: ${cell.name}' ]`;
  const isStopped = () => onNode(config, `${named} && qm status ${cell.vmid}`).then((status) => status === "status: stopped");
  let last = "";
  for (let attempt = 0; !(await isStopped()); attempt += 1) {
    if (!existsSync(`${keyDir}/id`)) throw new Error("The run's key is gone, so the Cell is left to its expiry job.");
    if (attempt >= 40) throw new Error(`The Cell did not turn off. ${last}`);
    // It may still be booting, so ask until it is off. The connection drops when it works.
    const shell = new CellShell(config, cell.vmid, keyDir);
    shell.forgetHost();
    await shell.run("sudo systemctl poweroff", { timeoutMs: 20_000 }).catch((error: Error) => (last = error.message.slice(-300)));
    await sleep(3_000);
  }
  return { ...cell, stopped: true, destroyCommand: `${named} && qm destroy ${cell.vmid} --purge --destroy-unreferenced-disks 0` };
}
