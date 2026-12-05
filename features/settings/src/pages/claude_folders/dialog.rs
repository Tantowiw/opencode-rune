//! The Add account dialog on the Claude Agent row (state: [`super::add`]).
//!
//! FORK-ONLY (see [`super`], <https://opencode.ai/docs/claude-agent>, "Use a second Claude
//! account"). Text is English and not a locale key: `scripts/tables-check.sh` wants every key in every
//! locale. Built from the shared dialog parts (`DialogSize`, `sized_modal`, the removal dialog's card).

use opencode_i18n::t;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::{self, DialogSize, Fit, button, dialog_window, sized_modal};
use rune::{Cx, El, Key, KeyEvent, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{ButtonVariant, TextInput};
use rune_theme_opencode::icons as ic;

use super::add::{self, Add, Failure, Models};
use crate::host::SettingsHost;
use crate::pages::BODY;

/// `dialog-title`: 15 on 20 at 530, -0.13 tracking (as the provider removal dialog's).
const TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);
const LABEL: TextStyle = TextStyle::new(13.0, 530.0).lh(18.0);
const CODE: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(18.0);

/// The command that signs a second account in to `folder`: `~` is the shell's home.
fn command(folder: &str) -> String {
    let folder = folder.trim();
    let folder = if folder.is_empty() { "~/.claude-2" } else { folder };
    let path = match folder.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => format!("$HOME{rest}"),
        _ => folder.to_owned(),
    };
    if cfg!(windows) {
        format!("$env:CLAUDE_CONFIG_DIR=\"{}\"; claude auth login", path.replace('/', "\\"))
    } else {
        format!("CLAUDE_CONFIG_DIR=\"{path}\" claude auth login")
    }
}

fn escape<H: SettingsHost + 'static>(s: &mut H, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != Key::Escape || ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.shift {
        return false;
    }
    add::close(s, tx);
    true
}

/// A read-only box with the command and a Copy button (the official Claude step's `claude-command`).
fn command_box<H: SettingsHost + 'static>(p: &Pal, value: String) -> El {
    let copy = value.clone();
    let copy_btn = el()
        .key("claude-add-copy")
        .role("button")
        .label_static(t!("ui.message.copy"))
        .size(24.0, 24.0)
        .mt(4.0)
        .radius(6.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .on_press_tx(move |s: &mut H, tx: &mut Tx| {
            tx.copy(copy.clone());
            s.toast_succeed(t!("common.copied").into(), copy.clone());
        })
        .child(icon(&ic::COPY, 16.0).color(p.v1_text_weak));
    row()
        .key("claude-add-command")
        .role("textbox")
        .label("Command")
        .w_full()
        .pr(4.0)
        .radius(6.0)
        .fill(p.layer1)
        .border(1.0, p.border)
        .border_layout()
        .child(
            row()
                .px(12.0)
                .py(8.0)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .center_y()
                .child(text(value).font(CODE).color(p.standard.text).selectable(true).wrap()),
        )
        .child(copy_btn)
}

fn field<H: SettingsHost + 'static>(s: &H, p: &Pal, label: &str, input: TextInput) -> El {
    let _ = s;
    col().w_full().gap(8.0).child(text(label.to_owned()).font(LABEL).color(p.v1_text_weak)).child(input.build(kit(p)))
}

/// The dialog while it is open (the overlay's render).
pub fn view<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let pages = s.settings_pages();
    let state = &pages.claude_folders.add;
    let (title, body, actions) = match state {
        Add::Closed => return Vec::new(),
        Add::Added { name, account, models, .. } => added::<H>(p, name, account, models),
        Add::Editing { .. } | Add::Checking { .. } | Add::Failed { .. } => form::<H>(s, p, state),
    };
    let inner = col().w_full().clip_rounded(12.0).child(col().padding(16.0).gap(16.0).child(text(title.clone()).font(TITLE).color(p.text).wrap()).child(body)).child(actions);
    let card = widgets::overlay(p, col())
        .key("claude-add")
        .role("dialog")
        .label(title)
        .radius(12.0)
        .fill(p.layer1)
        .modal_tx(true, |s: &mut H, tx: &mut Tx| add::close(s, tx))
        .child(inner);
    sized_modal("claude-add-modal", p, DialogSize::Large, Fit::Content, dialog_window(cx, s.zoom()), card)
}

fn added<H: SettingsHost + 'static>(p: &Pal, name: &str, account: &super::check::Account, models: &Models) -> (String, El, El) {
    let who = match (&account.email, &account.plan) {
        (Some(email), Some(plan)) => format!("{email} ({plan})"),
        (Some(email), None) => email.clone(),
        (None, Some(plan)) => plan.clone(),
        (None, None) => "a Claude account".to_owned(),
    };
    let body = col()
        .gap(8.0)
        .child(
            row()
                .gap(8.0)
                .child(icon(&ic::CIRCLE_CHECK, 16.0).color(p.text))
                .child(text(format!("Signed in as {who}.")).font(BODY).color(p.text).wrap().grow(1.0).shrink()),
        )
        .child(text("It is in the account list now. Your current account is unchanged until you pick it there.").font(BODY).color(p.muted).wrap())
        .child(models_line(p, models));
    let actions = row()
        .padding(16.0)
        .gap(8.0)
        .child(spacer())
        .child(button("Done", ButtonVariant::Ghost).on_press_tx(|s: &mut H, tx: &mut Tx| add::close(s, tx)).build(kit(p)).key("claude-add-done"))
        .child(button("Use it now", ButtonVariant::Submit).on_press_tx(|s: &mut H, tx: &mut Tx| add::use_now(s, tx)).build(kit(p)).key("claude-add-use").autofocus());
    (format!("Added “{name}”"), body, actions)
}

/// How writing the folder's model entries (the composer's model picker) went.
fn models_line(p: &Pal, models: &Models) -> El {
    match models {
        Models::Writing => text("Adding its models to the model picker…").key("claude-add-models").font(BODY).color(p.muted).wrap(),
        Models::Written(r) if r.changed > 0 => {
            let s = if r.changed == 1 { "" } else { "s" };
            text(format!("{} model{s} added to the model picker; they appear in a few seconds.", r.changed)).key("claude-add-models").font(BODY).color(p.muted).wrap()
        }
        Models::Written(_) => text("The model picker already has this folder's models.").key("claude-add-models").font(BODY).color(p.muted).wrap(),
        Models::Failed(why) => row()
            .key("claude-add-models")
            .gap(8.0)
            .child(icon(&ic::CIRCLE_BAN_SIGN, 14.0).color(p.danger).mt(3.0))
            .child(text(format!("Its models couldn't be added to the model picker: {why}")).role("alert").font(BODY).color(p.text).wrap().grow(1.0).shrink()),
    }
}

fn form<H: SettingsHost + 'static>(s: &H, p: &Pal, state: &Add) -> (String, El, El) {
    let Some(form) = state.form() else { return (String::new(), col(), row()) };
    let checking = matches!(state, Add::Checking { .. });
    let spell = s.settings().spellcheck;
    let folder = TextInput::new(&form.folder)
        .large()
        .label("Folder")
        .width(None)
        .spellcheck(false)
        .disabled(checking)
        .invalid(matches!(state, Add::Failed { why: Failure::Invalid(_), .. }))
        .on_edit(|s: &mut H| s.settings_pages_mut().claude_folders.folder_field_mut())
        .on_submit(|s: &mut H, tx: &mut Tx| add::press_check(s, tx))
        .on_key(|s: &mut H, ev: &KeyEvent, tx: &mut Tx| escape(s, ev, tx));
    let name = TextInput::new(&form.name)
        .large()
        .label("Name")
        .width(None)
        .spellcheck(spell)
        .disabled(checking)
        .on_edit(|s: &mut H| s.settings_pages_mut().claude_folders.name_field_mut())
        .on_submit(|s: &mut H, tx: &mut Tx| add::press_check(s, tx))
        .on_key(|s: &mut H, ev: &KeyEvent, tx: &mut Tx| escape(s, ev, tx));
    let mut body = col()
        .key("claude-add-form")
        .w_full()
        .gap(16.0)
        .child(
            text("Each Claude account signs in to its own folder. This adds a new one, so your current account stays as it is.")
                .font(BODY)
                .color(p.muted)
                .wrap(),
        )
        .child(field(s, p, "Folder", folder))
        .child(field(s, p, "Name in the account list", name))
        .child(
            col()
                .w_full()
                .gap(8.0)
                .child(text("Run this in a terminal").font(LABEL).color(p.v1_text_weak))
                .child(command_box::<H>(p, command(&form.folder.text)))
                .child(
                    text("Sign in to the other account in the browser it opens (use a private window if the browser is signed in to your current account), then press Check.")
                        .font(BODY)
                        .color(p.muted)
                        .wrap(),
                ),
        );
    if let Add::Failed { why, .. } = state {
        let words = match why {
            Failure::Invalid(why) => (*why).to_owned(),
            Failure::NotSignedIn => "Nobody is signed in to that folder yet. Run the command above, finish signing in, then press Check.".to_owned(),
            Failure::SameAccount => "That folder is signed in to the same account as your default folder. Sign in to the other account (a private window helps), then press Check.".to_owned(),
            Failure::Error(message) => message.clone(),
        };
        body = body.child(
            row()
                .key("claude-add-problem")
                .gap(8.0)
                .child(icon(&ic::CIRCLE_BAN_SIGN, 14.0).color(p.danger).mt(3.0))
                .child(text(words).role("alert").font(BODY).color(p.text).wrap().grow(1.0).shrink()),
        );
    }
    let primary = if checking {
        wait_button(p)
    } else {
        button("Check", ButtonVariant::Submit).on_press_tx(|s: &mut H, tx: &mut Tx| add::press_check(s, tx)).build(kit(p)).key("claude-add-check")
    };
    let actions = row()
        .padding(16.0)
        .gap(8.0)
        .child(spacer())
        .child(button(t!("common.cancel"), ButtonVariant::Ghost).on_press_tx(|s: &mut H, tx: &mut Tx| add::close(s, tx)).build(kit(p)).key("claude-add-cancel"))
        .child(primary);
    ("Add Claude account".to_owned(), body, actions)
}

/// The loading button the official Claude step shows while it checks.
fn wait_button(p: &Pal) -> El {
    let spinner = opencode_ui::style::activity_ring_sized(p, 16.0);
    button("Checking…", ButtonVariant::Loading)
        .label_with(move |font, ink| row().gap(6.0).center_y().child(spinner).child(text("Checking…").key("label").font(font).color(ink)))
        .disabled(true)
        .build(kit(p))
        .pl(6.0)
        .key("claude-add-checking")
        .role("status")
        .busy(true)
}
