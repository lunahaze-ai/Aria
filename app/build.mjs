// Checks and compiles the page into dist/. Run by build.rs.
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";

rmSync("dist", { recursive: true, force: true });
mkdirSync("dist");
const compiler = dirname(createRequire(import.meta.url).resolve("typescript/package.json"));
const result = spawnSync(process.execPath, [join(compiler, "bin", "tsc")], { stdio: "inherit" });
if (result.status !== 0) process.exit(1);
for (const file of ["index.html", "style.css"]) copyFileSync(join("ui", file), join("dist", file));
