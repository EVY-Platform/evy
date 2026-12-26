//! The Google accounts EVY can use: connect one, connect one again that Google signed out, or remove
//! one.

use evy_contracts::accounts::GoogleAccount;
use evy_host::api::Command;
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Styled as _,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};

use super::{Removal, ToolsPanel, line};

impl ToolsPanel {
    pub(super) fn render_accounts(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let t = &self.settings.theme;
        let texts = &self.settings.tools_panel.accounts;
        let google = &self.google;
        let purpose = if google.set_up {
            &texts.purpose
        } else {
            &texts.not_set_up
        };
        let accounts = google.accounts.iter();
        let accounts: Vec<_> = (accounts.map(|account| self.render_account(account, cx))).collect();
        let waiting = (google.signing_in)
            .then(|| line("google-signing-in", &texts.signing_in, t.palette.yellow));
        let failure = (google.failure.as_deref())
            .map(|failure| line("google-failure", failure, t.palette.red));
        v_flex()
            .id("google-accounts")
            .test_support()
            .px(t.spacing.xl)
            .py(t.spacing.lg)
            .gap(t.spacing.xs)
            .line_height(t.line_heights.small)
            .border_b(t.border_width)
            .border_color(t.palette.border)
            .child(
                line("google-title", &texts.title, t.palette.foreground)
                    .text_size(t.text.normal)
                    .font_weight(FontWeight::MEDIUM),
            )
            .child(line("google-purpose", purpose, t.palette.muted_foreground))
            .children(accounts)
            .children(waiting)
            .children(failure)
            .children(google.set_up.then(|| self.render_connect(cx)))
    }

    /// Each press opens a new page, in place of the one that is open.
    fn render_connect(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let t = &self.settings.theme;
        let texts = &self.settings.tools_panel.accounts;
        let label = if self.google.signing_in {
            &texts.open_again
        } else {
            &texts.connect
        };
        h_flex().pt(t.spacing.xs).child(
            Button::new("connect-google")
                .small()
                .label(label.as_str())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.removing = None;
                    this.send(Command::ConnectGoogle, cx);
                })),
        )
    }

    fn render_account(&self, account: &GoogleAccount, cx: &Context<Self>) -> AnyElement {
        let t = &self.settings.theme;
        let texts = &self.settings.tools_panel;
        let email = account.email.clone();
        let id = |part: &str| SharedString::from(format!("{part}-account-{}", account.email));
        let removal = Removal::Account(email);
        let removing = self.removing.as_ref() == Some(&removal);
        let remove = Button::new(id("remove"))
            .small()
            .ghost()
            .label(texts.actions.remove.as_str())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.removing = Some(removal.clone());
                cx.notify();
            }));
        let signed_out = (account.signed_out).then(|| {
            line(
                id("signed-out"),
                &texts.accounts.signed_out,
                t.palette.yellow,
            )
        });
        v_flex()
            .pt(t.spacing.xs)
            .child(
                h_flex()
                    .gap(t.spacing.md)
                    .child(
                        line(id("email"), &account.email, t.palette.secondary_foreground).flex_1(),
                    )
                    .children((!removing).then_some(remove)),
            )
            .children(signed_out)
            .children(removing.then(|| self.render_confirmation(id, cx)))
            .into_any_element()
    }
}
