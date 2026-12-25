(() => {
  const host = globalThis.__host;
  delete globalThis.__host;
  const call = (name, ...values) => {
    const answer = JSON.parse(host(name, JSON.stringify(values)));
    if (answer.error !== undefined) throw new Error(answer.error);
    return answer.value;
  };
  const text = (value) => (typeof value === "string" ? value : JSON.stringify(value));
  const known = { command: new Map(), check: new Map(), view: new Map(), deployment: new Map() };
  const register = (kind) => (extension) => {
    const { id, title } = extension;
    if (typeof id !== "string" || typeof title !== "string") {
      throw new Error(`A ${kind} needs an id and a title`);
    }
    if (known[kind].has(id)) throw new Error(`Two extensions are named ${id}`);
    known[kind].set(id, extension);
  };
  const log = (...values) => call("log", values.map(text).join(" "));
  globalThis.console = { log, info: log, warn: log, error: log };
  globalThis.grindstone = Object.freeze({
    command: register("command"),
    check: register("check"),
    view: register("view"),
    deployment: register("deployment"),
    pack: () => call("pack"),
    files: (folder = "") => call("files", folder),
    read: (path) => call("read", path),
    write: (path, content) => call("write", path, text(content)),
    secret: (name) => call("secret", name),
    fetch: (url, options = {}) => call("fetch", url, options),
    upload: (url, options = {}) => call("upload", url, options),
    log,
  });
  return {
    list: () =>
      JSON.stringify(
        Object.entries(known).flatMap(([kind, extensions]) =>
          [...extensions.values()].map(({ id, title, file }) => ({ kind, id, title, file })),
        ),
      ),
    run: async (kind, id, step, values) => {
      const extension = known[kind].get(id);
      if (!extension || typeof extension[step] !== "function") {
        throw new Error(`The ${kind} ${id} has no function named ${step}`);
      }
      const result = await extension[step](...JSON.parse(values));
      return JSON.stringify(result === undefined ? null : result);
    },
  };
})();
