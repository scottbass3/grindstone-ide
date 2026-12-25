grindstone.command({
  id: "announce",
  title: "Announce this version on Discord",
  run() {
    const pack = grindstone.pack();
    const mods = pack.mods.filter((mod) => !mod.disabled).length;
    const content = `**${pack.name} ${pack.version}** is available: Minecraft ${pack.minecraft}, ${mods} mods.`;
    const answer = grindstone.fetch(grindstone.secret("webhook"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: { content, allowed_mentions: { parse: [] } },
    });
    if (!answer.ok) throw new Error(`Discord answered with error ${answer.status}`);
    grindstone.log("The message was sent");
  },
});
