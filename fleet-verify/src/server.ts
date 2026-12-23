import { readFileSync } from "node:fs";
import { loadConfig } from "./config";
import { runJob } from "./run";
import { startService } from "./service";

const take = (name: string): string => {
  const value = process.env[name];
  if (!value) throw new Error(`${name} is not set. Start the service with run.sh.`);
  delete process.env[name]; // child processes never inherit it
  return value;
};

const config = loadConfig();
const model = { name: config.model, url: config.modelUrl, key: take("ANTHROPIC_AUTH_TOKEN") };
startService({
  config,
  appId: (JSON.parse(readFileSync(`${config.stateDir}/app.json`, "utf8")) as { id: number }).id,
  key: take("FLEET_VERIFY_APP_KEY"),
  secret: take("FLEET_VERIFY_WEBHOOK_SECRET"),
  log: (message) => console.log(`${new Date().toISOString()} ${message}`),
  run: (...args) => runJob(config, model, ...args),
});
