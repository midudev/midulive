// La versión inicial de ambas páginas y sus datos estructurados salen de Cargo.
if (Bun.version !== "1.5.0") throw new Error("Se necesita Bun 1.5.0");

const manifest = Bun.TOML.parse(await Bun.file("Cargo.toml").text()) as {
  package: { version: string };
};
const { version } = manifest.package;
if (!version) throw new Error("Falta package.version en Cargo.toml");

const write = Bun.argv.includes("--write");
const pages = await Promise.all(
  ["web/index.html", "web/es/index.html"].map(async (path) => {
    const html = await Bun.file(path).text();
    const metadata = /"softwareVersion"\s*:\s*"[^"]*"/g;
    const label = /<span data-version>[^<]*<\/span>/g;
    if (html.match(metadata)?.length !== 1 || html.match(label)?.length !== 1) {
      throw new Error(
        `${path} debe tener una versión visible y otra en JSON-LD`,
      );
    }
    const updated = html
      .replace(metadata, `"softwareVersion": "${version}"`)
      .replace(label, `<span data-version>${version}</span>`);
    const json = updated.match(
      /<script type="application\/ld\+json">([\s\S]*?)<\/script>/,
    )?.[1];
    const app =
      json &&
      JSON.parse(json)["@graph"].find(
        (entry: Record<string, unknown>) =>
          entry["@type"] === "SoftwareApplication",
      );
    if (app?.softwareVersion !== version)
      throw new Error(`JSON-LD incorrecto en ${path}`);
    if (!write && html !== updated)
      throw new Error(`${path} no coincide con Cargo.toml (${version})`);
    return { path, html, updated };
  }),
);

// Valida los dos idiomas antes de modificar el primero.
if (write) {
  for (const { path, html, updated } of pages) {
    if (html !== updated) await Bun.write(path, updated);
  }
}
