import { readFileSync } from "node:fs";

export type Config = {
  /** Jobs, evidence and the App id live here. Keep it off the repository. */
  stateDir: string;
  /** Loopback port of the webhook listener. */
  port: number;
  webhookPath: string;
  /** The GitHub App's public webhook address. Only `webhookPath` is public. */
  webhookUrl: string;
  /** Private address of the one-time setup page. */
  setupUrl: string;
  /** The organization that owns the GitHub App. */
  org: string;
  /** Repositories that may ask for a run, and the recipe each one uses. */
  targets: Record<string, { recipe: string; skill: string }>;
  cell: {
    /** SSH alias of the Proxmox node, as root. */
    node: string;
    /** SSH alias of the only host a Cell accepts SSH from. */
    jump: string;
    /** Checkout that holds the Factory Cell scripts. */
    scripts: string;
    vmidMin: number;
    vmidMax: number;
    ipPrefix: string;
    ipBase: number;
    /** Private `host:port` services that are up. A Cell must fail to reach every one of them. */
    liveTargets: string[];
    memoryMib: number;
    diskGib: number;
  };
  /** Only for tests or GitHub Enterprise. */
  githubApi?: string;
  model: string;
  /** Anthropic-compatible address of the model gateway. */
  modelUrl: string;
  /** Command that uploads files privately and prints one URL per file. */
  publish: string[];
};

export function loadConfig(): Config {
  const path = process.env.FLEET_VERIFY_CONFIG;
  if (!path) throw new Error("Set FLEET_VERIFY_CONFIG to the private config file.");
  return JSON.parse(readFileSync(path, "utf8")) as Config;
}
