import { expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

test("la versión visible y el JSON-LD se actualizan juntos en ambos idiomas", async () => {
  const cwd = await mkdtemp(join(tmpdir(), "midulive-web-"));
  const pages = ["web/index.html", "web/es/index.html"];
  const run = (...args: string[]) =>
    Bun.spawnSync(
      [process.execPath, join(import.meta.dir, "web-version.ts"), ...args],
      { cwd },
    );
  try {
    await Bun.write(
      join(cwd, "Cargo.toml"),
      '[package]\nversion = "1.2.3-test"\n',
    );
    for (const path of pages) await Bun.write(join(cwd, path), Bun.file(path));
    expect(run().exitCode).not.toBe(0);
    expect(run("--write").exitCode).toBe(0);
    expect(run().exitCode).toBe(0);
    for (const path of pages) {
      const page = await Bun.file(join(cwd, path)).text();
      expect(page).toContain('"softwareVersion": "1.2.3-test"');
      expect(page).toContain("<span data-version>1.2.3-test</span>");
    }
    const first = Bun.file(join(cwd, pages[0]));
    const before = await first.text();
    await Bun.write(join(cwd, "Cargo.toml"), '[package]\nversion = "1.2.3"\n');
    await Bun.write(
      join(cwd, pages[1]),
      before.replace('"@graph":', "malformed"),
    );
    expect(run("--write").exitCode).not.toBe(0);
    expect(await first.text()).toBe(before);
  } finally {
    await rm(cwd, { recursive: true, force: true });
  }
});
