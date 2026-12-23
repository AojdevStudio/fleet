import { randomBytes } from "node:crypto";
import { mkdirSync, readFileSync } from "node:fs";
import type { Config } from "./config";
import { type ExecOptions, exec } from "./exec";
import type { Cell } from "./jobs";

const NAME = /^factory-cell-\d+-[0-9a-f]{12}$/;
const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));
const onNode = (config: Config, script: string, options?: ExecOptions) =>
  exec("ssh", ["-o", "BatchMode=yes", config.cell.node, script], options);

/** SSH access to one Cell, with a key made for this run only. */
export class CellShell {
  readonly args: string[];
  constructor(config: Config, vmid: number, keyDir: string) {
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
  /** Copies a Cell folder here. The files are untrusted data and are never executed. */
  async pull(remoteDir: string, localDir: string): Promise<void> {
    mkdirSync(localDir, { recursive: true });
    const tar = await this.run(`tar -C ${remoteDir} -cf - .`, { timeoutMs: 300_000 });
    await exec("tar", ["-xf", "-", "-C", localDir, "--no-same-owner"], { input: tar });
  }
}

/** Clones a Cell with the homelab's own script, which writes the firewall before the first boot. */
export async function createCell(
  config: Config,
  runId: string,
  keyDir: string,
  found: (cell: Cell) => void,
): Promise<CellShell> {
  mkdirSync(keyDir, { recursive: true, mode: 0o700 });
  await exec("ssh-keygen", ["-q", "-t", "ed25519", "-N", "", "-C", "fleet-verify", "-f", `${keyDir}/id`]);
  const used = JSON.parse(
    (await onNode(config, "pvesh get /cluster/resources --type vm --output-format json")).toString(),
  ) as { vmid: number }[];
  const taken = new Set(used.map((vm) => vm.vmid));
  let vmid = config.cell.vmidMin;
  while (taken.has(vmid)) vmid += 1;
  if (vmid > config.cell.vmidMax) throw new Error("Every Cell slot is taken. A person must destroy a stopped Cell first.");

  const stage = `/root/fleet-verify-${randomBytes(6).toString("hex")}`;
  const files = await exec("git", [
    ...["-C", config.cell.scripts, "archive", "origin/main"],
    ...["proxmox/factory-cells", "proxmox/firewall", "proxmox-templates/factory-cell/cloud-init"],
  ]);
  try {
    await onNode(config, `mkdir -m 700 ${stage} && tar -xf - -C ${stage}`, { input: files });
    await onNode(config, `cat > ${stage}/run.pub`, { input: readFileSync(`${keyDir}/id.pub`) });
    try {
      await onNode(
        config,
        `bash ${stage}/proxmox/factory-cells/cell-lifecycle.sh create --apply --vmid ${vmid} --run-id ${runId} --arm-id fleet-verify --arm-pubkey ${stage}/run.pub --memory ${config.cell.memoryMib} --disk ${config.cell.diskGib}`,
        { timeoutMs: 300_000 },
      );
    } finally {
      // The run id is unique, so this names only a Cell this call made, even when create failed half way.
      const name = (
        await onNode(
          config,
          `n=$(sed -n 's/^name: //p;/^\\[/q' /etc/pve/qemu-server/${vmid}.conf 2>/dev/null); grep -qsF '"run_id": "${runId}"' "/var/lib/vz/snippets/$n-user.yaml" && echo "$n" || true`,
        )
      )
        .toString()
        .trim();
      if (NAME.test(name)) found({ vmid, name, stopped: false });
    }
  } finally {
    await onNode(config, `rm -rf ${stage}`);
  }

  const shell = new CellShell(config, vmid, keyDir);
  for (let attempt = 0; ; attempt += 1) {
    try {
      await shell.run("cloud-init status --wait >/dev/null; test -s /etc/factory-cell/metadata.json", { timeoutMs: 180_000 });
      break;
    } catch (error) {
      if (attempt >= 30) throw error;
      await sleep(5_000);
    }
  }
  // Untrusted code only enters a Cell that has shown it cannot reach the private network.
  const gateway = `${config.cell.ipPrefix}1`;
  const closed = (port: number) => `! timeout 4 bash -c '</dev/tcp/${gateway}/${port}' 2>/dev/null`;
  await shell.run(`curl -sS -o /dev/null -m 20 https://registry.npmjs.org/ && ${closed(443)} && ${closed(22)}`);
  return shell;
}

/** Shuts the Cell down after checking its name. Destroying it stays a person's decision. */
export async function stopCell(config: Config, cell: Cell): Promise<Cell> {
  if (!NAME.test(cell.name)) throw new Error("Not a Factory Cell name.");
  const named = `[ "$(sed '/^\\[/,$d' /etc/pve/qemu-server/${cell.vmid}.conf | grep '^name:')" = 'name: ${cell.name}' ]`;
  const stopped = `qm status ${cell.vmid} | grep -q stopped`;
  await onNode(config, `${named} && { ${stopped} || qm shutdown ${cell.vmid} --timeout 90; } && ${stopped}`, { timeoutMs: 150_000 });
  return { ...cell, stopped: true, destroyCommand: `${named} && qm destroy ${cell.vmid} --purge --destroy-unreferenced-disks 0` };
}
