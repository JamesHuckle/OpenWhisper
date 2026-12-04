// Shared by the tests that run the repository's PowerShell scripts with shell
// stand-ins for the tools they call.
import { spawnSync } from "node:child_process";
import { stripVTControlCharacters } from "node:util";

export const noPowerShell = process.platform === "win32" || spawnSync("pwsh", ["-v"]).error
  ? "needs PowerShell on Linux or macOS"
  : false;

// PowerShell wraps long error messages, starts each line with "     | " and
// colours them, even with NO_COLOR set.
export const unwrapped = (output) => stripVTControlCharacters(output).replace(/\s*\n\s*\|?\s*/g, " ");
