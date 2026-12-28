//! My Google account in the Tools panel: connect one, connect it again after Google ended the
//! sign-in, put another in its place, or remove it. Nothing is drawn when this copy of EVY has no
//! Google client.

use evy_contracts::accounts::{GoogleAccount, GoogleAccounts};
use evy_host::api::{Command, Commands, HostSnapshot};
use gpui::{AnyElement, Context, IntoElement, ParentElement as _, Render, Window, div};
use gpui_kit::component::{Sizable as _, button::Button, v_flex};

use crate::panel::{self, line};
use crate::settings::{DesktopSettings, current};

#[derive(Debug)]
pub(crate) struct AccountsSection {
    settings: &'static DesktopSettings,
    commands: Commands,
    google: GoogleAccounts,
    /// I pressed Remove and have to confirm it.
    removing: bool,
}

impl AccountsSection {
    pub(crate) fn new(commands: Commands, snapshot: &HostSnapshot, cx: &Context<Self>) -> Self {
        AccountsSection {
            settings: current(cx),
            commands,
            google: snapshot.google.clone(),
            removing: false,
        }
    }

    pub(crate) fn set_snapshot(&mut self, snapshot: &HostSnapshot, cx: &mut Context<Self>) {
        if self.google == snapshot.google {
            return;
        }
        let [before, now] = [&self.google, &snapshot.google]
            .map(|google| google.account.as_ref().map(|a| &a.email));
        self.removing &= before == now;
        self.google = snapshot.google.clone();
        cx.notify();
    }

    /// Takes back a removal I have not confirmed.
    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        self.removing = false;
        cx.notify();
    }

    fn confirm_removal(&mut self, cx: &mut Context<Self>) {
        self.commands.tell(Command::DisconnectGoogle);
        self.cancel(cx);
    }

    fn render_account(&self, account: &GoogleAccount) -> AnyElement {
        let palette = &self.settings.theme.palette;
        let signed_out = &self.settings.tools_panel.accounts.signed_out;
        let signed_out =
            (account.signed_out).then(|| line("google-signed-out", signed_out, palette.yellow));
        v_flex()
            .child(line(
                "google-email",
                &account.email,
                palette.secondary_foreground,
            ))
            .children(signed_out)
            .into_any_element()
    }

    fn render_buttons(&self, cx: &Context<Self>) -> AnyElement {
        let ui = self.settings;
        let texts = &ui.tools_panel;
        if self.removing {
            let (confirm, cancel) = (Self::confirm_removal, Self::cancel);
            return panel::confirm_remove_row("google", ui, cx, confirm, cancel);
        }
        let accounts = &texts.accounts;
        let connect = match &self.google.account {
            _ if self.google.signing_in => &accounts.open_again,
            Some(account) if !account.signed_out => &accounts.connect_another,
            _ => &accounts.connect,
        };
        // Each press opens a new page, in place of the one that is open.
        let connect = Button::new("connect-google")
            .small()
            .label(connect.as_str())
            .on_click(cx.listener(|this, _, _, _| this.commands.tell(Command::ConnectGoogle)));
        let remove = self.google.account.is_some().then(|| {
            Button::new("remove-google")
                .small()
                .label(texts.actions.remove.as_str())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.removing = true;
                    cx.notify();
                }))
        });
        // Remove is first, so that the button that confirms it is under the pointer.
        (panel::section_buttons(ui).children(remove).child(connect)).into_any_element()
    }
}

impl Render for AccountsSection {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let google = &self.google;
        if !google.set_up {
            return div().into_any_element();
        }
        let t = &self.settings.theme;
        let texts = &self.settings.tools_panel.accounts;
        let account = google.account.as_ref();
        let signing_in = (google.signing_in)
            .then(|| line("google-signing-in", &texts.signing_in, t.palette.yellow));
        let failure = (google.failure.as_deref())
            .map(|failure| line("google-failure", failure, t.palette.red));
        panel::section("accounts-section", self.settings)
            .child(panel::section_title(
                "google-title",
                &texts.title,
                self.settings,
            ))
            .child(line(
                "google-purpose",
                &texts.purpose,
                t.palette.muted_foreground,
            ))
            .children(account.map(|account| self.render_account(account)))
            .children(signing_in)
            .children(failure)
            .child(self.render_buttons(cx))
            .into_any_element()
    }
}
