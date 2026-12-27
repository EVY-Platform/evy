//! Choosing another address and model, in the model's part of the Tools panel: the address I type,
//! the models EVY found there, and what the change replaces, which I confirm.

use evy_contracts::fill;
use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use evy_host::api::model::{Found, ListedModels, ModelPair, ModelUse};
use evy_host::api::{Command, Commands};
use gpui::{
    AnyElement, AppContext as _, Context, DismissEvent, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Window, div,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    radio::Radio,
    v_flex,
};

use crate::panel::line;
use crate::settings::{ChooseTexts, DesktopSettings, current};

#[derive(Debug)]
pub(crate) struct ModelForm {
    settings: &'static DesktopSettings,
    commands: Commands,
    agents: ModelUse,
    address: Entity<InputState>,
    /// The address whose models I asked for. `None`: I typed another since.
    asked: Option<String>,
    /// The one I clicked, in place of the one EVY proposes.
    clicked: Option<String>,
    /// I have to confirm what the change replaces.
    confirming: bool,
    /// The change I confirmed last.
    sent: Option<ModelPair>,
    _subscription: Subscription,
}

/// I close it.
impl EventEmitter<DismissEvent> for ModelForm {}

impl ModelForm {
    /// The form of the pair in use, whose models are asked for at once.
    pub(crate) fn new(
        commands: Commands,
        agents: ModelUse,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let used = agents.pair.address.clone();
        let address = cx.new(|cx| InputState::new(window, cx).default_value(used));
        let subscription = cx.subscribe_in(
            &address,
            window,
            |this, _, event: &InputEvent, _, cx| match event {
                InputEvent::PressEnter { .. } => this.ask(cx),
                InputEvent::Change => this.forget(cx),
                _ => {}
            },
        );
        let mut form = ModelForm {
            settings: current(cx),
            commands,
            agents,
            address,
            asked: None,
            clicked: None,
            confirming: false,
            sent: None,
            _subscription: subscription,
        };
        form.ask(cx);
        form
    }

    pub(crate) fn set_agents(&mut self, agents: &ModelUse, cx: &mut Context<Self>) {
        if self.agents == *agents {
            return;
        }
        self.agents = agents.clone();
        self.confirming &= self.agents.no_pair_change.is_none() && self.choice().is_some();
        cx.notify();
    }

    /// Whether EVY uses the pair I confirmed.
    pub(crate) fn is_done(&self) -> bool {
        self.agents.change.is_none() && self.sent.as_ref() == Some(&self.agents.pair)
    }

    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        self.confirming = false;
        cx.notify();
    }

    fn texts(&self) -> &'static ChooseTexts {
        &self.settings.tools_panel.model.choose
    }

    /// What was listed is of another address than the one that is typed.
    fn forget(&mut self, cx: &mut Context<Self>) {
        self.asked = None;
        self.clicked = None;
        self.cancel(cx);
    }

    fn ask(&mut self, cx: &mut Context<Self>) {
        self.forget(cx);
        let address = match self.agents.set_by.address {
            Some(_) => self.agents.pair.address.clone(),
            None => self.address.read(cx).value().to_string(),
        };
        self.asked = Some(address.clone());
        self.commands.tell(Command::ListModels { address });
    }

    fn listed(&self) -> Option<&ListedModels> {
        let listed = self.agents.listed.as_ref();
        listed.filter(|listed| self.asked.as_ref() == Some(&listed.asked))
    }

    /// The pair that **Check and save** is for.
    fn choice(&self) -> Option<ModelPair> {
        let ListedModels { address, found, .. } = self.listed()?;
        let Found::Models { proposed, .. } = found else {
            return None;
        };
        let model = match self.agents.set_by.model {
            Some(_) => Some(&self.agents.pair.model),
            None => self.clicked.as_ref().or(proposed.as_ref()),
        };
        Some(ModelPair {
            address: address.clone(),
            model: model?.clone(),
        })
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Some(pair) = self.choice() {
            self.sent = Some(pair.clone());
            self.commands.tell(Command::ChangeModel(pair));
        }
        self.cancel(cx);
    }

    /// What the change replaces, as the profiles name it.
    fn replaces(&self) -> String {
        let texts = self.texts();
        if let Some(chosen) = &self.agents.chat {
            return fill(&texts.keeps, &[("model", chosen)]);
        }
        let mut said = vec![texts.replaces.clone()];
        let mut before: Option<&ModelBinding> = None;
        for (kind, named) in &self.agents.profiles {
            said.push(match before {
                Some(before) if is_same(before, named) => {
                    fill(&texts.uses_the_same, &[("agent", kind.display_name())])
                }
                _ => uses(texts, *kind, named),
            });
            before = Some(named);
        }
        said.join(" ")
    }

    fn render_address(&self, cx: &Context<Self>) -> AnyElement {
        let t = &self.settings.theme;
        let texts = self.texts();
        if let Some(variable) = self.agents.set_by.address {
            let values = [
                ("address", self.agents.pair.address.as_str()),
                ("variable", variable),
            ];
            let said = fill(&texts.address_set, &values);
            return line("model-address-set", &said, t.palette.foreground).into_any_element();
        }
        let input = Input::new(&self.address)
            .id("model-address")
            .small()
            .font_family(t.mono_font.as_str());
        let list = Button::new("list-models")
            .small()
            .label(texts.list.as_str())
            .on_click(cx.listener(|this, _, _, cx| this.ask(cx)));
        v_flex()
            .gap(t.spacing.xs)
            .child(line(
                "model-address-label",
                &texts.address,
                t.palette.foreground,
            ))
            .child(
                h_flex()
                    .gap(t.spacing.md)
                    .child(div().flex_1().min_w_0().child(input))
                    .child(list),
            )
            .into_any_element()
    }

    /// The models at the address, or why there are none to choose from.
    fn render_models(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let t = &self.settings.theme;
        let texts = self.texts();
        let mut shown = Vec::new();
        if let Some(variable) = self.agents.set_by.model {
            let model = self.agents.pair.model.as_str();
            let said = fill(
                &texts.model_set,
                &[("model", model), ("variable", variable)],
            );
            shown.push(line("model-name-set", &said, t.palette.foreground).into_any_element());
        }
        let Some(ListedModels { address, found, .. }) = self.listed() else {
            return shown;
        };
        let at = |text: &str| fill(text, &[("address", address)]);
        let muted = t.palette.muted_foreground;
        let (models, defaults) = match found {
            Found::Asking => {
                shown.push(line("models-asked", &at(&texts.asking), muted).into_any_element());
                return shown;
            }
            Found::Failed(why) => {
                shown.push(line("models-failed", why, t.palette.red).into_any_element());
                return shown;
            }
            Found::Models { .. } if self.agents.set_by.model.is_some() => return shown,
            Found::Models { models, .. } if models.is_empty() => {
                shown.push(line("models-none", &at(&texts.none), muted).into_any_element());
                return shown;
            }
            Found::Models {
                models, defaults, ..
            } => (models, defaults),
        };
        let chosen = self.choice().map(|pair| pair.model);
        shown.extend(models.iter().map(|model| {
            let label = if defaults.contains(model) {
                fill(&texts.default, &[("model", model)])
            } else {
                model.clone()
            };
            let clicked = model.clone();
            Radio::new(SharedString::from(format!("model-choice-{model}")))
                .small()
                .label(label)
                .checked(chosen.as_ref() == Some(model))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.clicked = Some(clicked.clone());
                    this.cancel(cx);
                }))
                .into_any_element()
        }));
        shown
    }

    /// The button that starts the change beside the one that closes the form, or what the change replaces
    /// and my yes or no to that.
    fn render_change(&self, cx: &Context<Self>) -> AnyElement {
        let t = &self.settings.theme;
        let texts = self.texts();
        if !self.confirming {
            let off = self.choice().is_none() || self.agents.no_pair_change.is_some();
            let check = Button::new("check-model")
                .small()
                .primary()
                .label(texts.check.as_str())
                .disabled(off)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.confirming = true;
                    cx.notify();
                }));
            let close = Button::new("close-model-form")
                .small()
                .ghost()
                .label(texts.close.as_str())
                .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)));
            let buttons = h_flex().gap(t.spacing.md).child(check).child(close);
            return buttons.into_any_element();
        }
        let confirm = Button::new("confirm-model")
            .small()
            .primary()
            .label(texts.confirm.as_str())
            .on_click(cx.listener(|this, _, _, cx| this.confirm(cx)));
        let cancel = Button::new("cancel-model")
            .small()
            .ghost()
            .label(texts.cancel.as_str())
            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)));
        v_flex()
            .id("model-dialog")
            .test_support()
            .p(t.spacing.lg)
            .gap(t.spacing.md)
            .border(t.border_width)
            .border_color(t.palette.border)
            .rounded(t.radii.medium)
            .child(line(
                "model-replaces",
                &self.replaces(),
                t.palette.foreground,
            ))
            .child(h_flex().gap(t.spacing.md).child(confirm).child(cancel))
            .into_any_element()
    }
}

/// Whether two profiles name the same model of the same server. Each agent has a name of its own for a
/// provider, which says what the server is only where no address does.
fn is_same(one: &ModelBinding, other: &ModelBinding) -> bool {
    let provider = one.address.is_some() || one.provider == other.provider;
    provider && (&one.model, &one.address) == (&other.model, &other.address)
}

fn uses(texts: &ChooseTexts, kind: RuntimeKind, named: &ModelBinding) -> String {
    let (text, (name, value)) = match &named.address {
        Some(address) => (&texts.uses_at, ("address", address)),
        None => (&texts.uses_of, ("provider", &named.provider)),
    };
    let values = [
        ("agent", kind.display_name()),
        ("model", &named.model),
        (name, value),
    ];
    fill(text, &values)
}

impl Render for ModelForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.settings.theme;
        let texts = self.texts();
        let muted = t.palette.muted_foreground;
        let elsewhere = (self.listed()).and_then(|listed| listed.elsewhere.as_deref());
        let sent_there = elsewhere.map(|host| fill(&texts.sent_there, &[("host", host)]));
        let agents = &self.agents;
        let checking = (agents.change.as_ref()).is_some_and(|change| change.failed.is_none());
        let refused = agents.no_pair_change.as_deref().filter(|_| !checking);
        v_flex()
            .id("model-form")
            .test_support()
            .pt(t.spacing.xs)
            .gap(t.spacing.md)
            .child(self.render_address(cx))
            .children(self.render_models(cx))
            .children(sent_there.map(|said| line("model-sent-there", &said, muted)))
            .child(line("model-measured", &texts.measured, muted))
            .children(refused.map(|why| line("model-no-pair-change", why, muted)))
            .child(self.render_change(cx))
    }
}
