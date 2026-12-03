// Shared by the tests that run the repository's PowerShell scripts with shell
// stand-ins for the tools they call.
import { spawnSync } from "node:child_process";

export const noPowerShell = process.platform === "win32" || spawnSync("pwsh", ["-v"]).error
  ? "needs PowerShell on Linux or macOS"
  : false;

// PowerShell wraps long error messages and starts each line with "     | ".
export const unwrapped = (output) => output.replace(/\s*\n\s*\|?\s*/g, " ");
