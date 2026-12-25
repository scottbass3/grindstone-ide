const isScript = (path) => path.endsWith(".js");

grindstone.check({
  id: "todo",
  title: "Things left to do in the scripts",
  run() {
    return grindstone.files("kubejs/").filter(isScript).flatMap((path) =>
      grindstone.read(path).split("\n").flatMap((text, index) => {
        const found = text.match(/\/\/\s*(TODO|FIXME)\b:?\s*(.*)/);
        if (!found) return [];
        return [{ severity: "info", message: found[2] || found[1], path, line: index + 1 }];
      }),
    );
  },
});

grindstone.command({
  id: "sort-lang",
  title: "Sort the translations by key",
  run() {
    const isLang = (path) => /^kubejs\/assets\/[^/]+\/lang\/[^/]+\.json$/.test(path);
    for (const path of grindstone.files("kubejs/assets/").filter(isLang)) {
      const sorted = Object.entries(JSON.parse(grindstone.read(path))).sort(([a], [b]) =>
        a < b ? -1 : 1,
      );
      grindstone.write(path, JSON.stringify(Object.fromEntries(sorted), null, 2) + "\n");
      grindstone.log(`${path}: ${sorted.length} translations`);
    }
  },
});

const FIELDS = [
  { key: "tracingDistance", label: "Distance", type: "number", help: "In blocks" },
  { key: "renderNametagsThroughWalls", label: "Names through walls", type: "boolean" },
  { key: "tickCulling", label: "Pause what is hidden", type: "boolean" },
];

grindstone.view({
  id: "entity-culling",
  title: "Entity Culling",
  file: "config/entityculling.json",
  open(text) {
    const config = JSON.parse(text);
    return FIELDS.map((field) => ({ ...field, value: config[field.key] }));
  },
  save(text, values) {
    return JSON.stringify({ ...JSON.parse(text), ...values }, null, 2) + "\n";
  },
});
