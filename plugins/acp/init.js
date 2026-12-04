// The ACP plugin's window half: each agent's row in Settings › Servers (its health, name and the
// ACP badge). The app half (`app.js`) runs the agents' bridges and lists them as the `acp`
// server source.

const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");

    function row(v, props) {
        const h = props.health;
        const version = h ? `${h.healthy}|${h.checking}|${h.incompatible}|${h.version}` : "none";
        return v.Memo(`acp-row-${props.id}`, version, () => {
            const name = ui.row({ gap: 4, align: "center", minW: 0 }, [
                ui.text(I18n.T(`agent.${props.id}`), { size: 13, weight: "medium", lineHeight: 16, color: "text-chrome", truncate: true, shrink: true }),
                ui.row({ px: 4, py: 2, radius: 3, border: "border-base", borderWidth: 1 }, [
                    ui.text(I18n.T("label"), { size: 9, weight: "regular", lineHeight: 9, color: "text-muted" }),
                ]),
            ]);
            const copy = ui.col({ grow: 1, shrink: true, minW: 0, gap: 6 }, [
                name,
                ui.text(I18n.T(`row.detail.${props.id}`), { size: 11, weight: "regular", lineHeight: 11, color: "text-muted" }),
            ]);
            const indicator = props.health != null ? ui.serverIndicator({ health: props.health }) : ui.serverIndicator({ connecting: true });
            return ui.row({ key: `acp-row-${props.id}`, w: "full", gap: 10, align: "center" }, [indicator, copy]);
        });
    }

    ctx.AddServerSource({ id: "acp", title: I18n.T("source.title"), order: 3, row });
});