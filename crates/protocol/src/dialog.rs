//! Dialog model — port of `net.minecraft.server.dialog.*` (26.1.2) limited to
//! the server-side *encode* direction used by
//! `ClientboundShowDialogPacket`'s inline `Holder<Dialog>` payload.
//!
//! Field order and optional-with-default omission mirror the DFU
//! `RecordCodecBuilder` serialization exactly (`CommonDialogData.MAP_CODEC`
//! etc.), which is what the byte-level oracle tests pin.
//!
//! Vanilla anchors: `Dialog`, `CommonDialogData`,
//! `CommonButtonData`, `ActionButton`, `DialogAction`,
//! `NoticeDialog`, `ConfirmationDialog`, `MultiActionDialog`,
//! `ServerLinksDialog`, `DialogListDialog`, `body/PlainMessage`,
//! `body/ItemBody`, `input/*`, `action/StaticAction`,
//! `action/CustomAll`, `action/CommandTemplate`,
//! `network/chat/ClickEvent` (static action value codecs).

use mc_nbt::{Compound, List, Tag};

use crate::text::Text;
use crate::Identifier;

fn component(text: &Text) -> Tag {
    text.to_nbt()
}

fn bool_tag(v: bool) -> Tag {
    // `NbtOps.createBoolean` — Codec.BOOL serializes as ByteTag.
    Tag::Byte(if v { 1 } else { 0 })
}

fn id_str(id: &Identifier) -> String {
    id.to_string()
}

// ---------------------------------------------------------------------------
// CommonDialogData + DialogAction
// ---------------------------------------------------------------------------

/// `DialogAction` (`CommonDialogData.afterAction`, of DialogAction).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogAfterAction {
    /// `"close"` (id 0, default).
    Close,
    /// `"none"` (id 1) — screen stays open; the server re-shows to refresh.
    None,
    /// `"wait_for_response"` (id 2).
    WaitForResponse,
}

impl DialogAfterAction {
    fn name(self) -> &'static str {
        match self {
            Self::Close => "close",
            Self::None => "none",
            Self::WaitForResponse => "wait_for_response",
        }
    }
}

/// `CommonDialogData` — shared base block inlined into every dialog type.
/// Defaults: `can_close_with_escape=true`, `pause=true`, `after_action=close`,
/// `body=[]`, `inputs=[]` — equal-to-default fields are omitted on the wire
/// (`optionalFieldOf` semantics).
#[derive(Clone, Debug)]
pub struct CommonDialogData {
    pub title: Text,
    pub external_title: Option<Text>,
    pub can_close_with_escape: bool,
    pub pause: bool,
    pub after_action: DialogAfterAction,
    pub body: Vec<DialogBody>,
    pub inputs: Vec<DialogInput>,
}

impl Default for CommonDialogData {
    fn default() -> Self {
        Self {
            title: Text::literal(""),
            external_title: None,
            can_close_with_escape: true,
            pause: true,
            after_action: DialogAfterAction::Close,
            body: Vec::new(),
            inputs: Vec::new(),
        }
    }
}

impl CommonDialogData {
    /// `DialogBase.builder(title)` — the plugin's screens always use the
    /// defaults (`pause=true` except ActionScreen's `afterAction == NONE`
    /// path, where pause is forced false).
    pub fn titled(title: Text) -> Self {
        Self { title, ..Default::default() }
    }

    fn write_into(&self, c: &mut Compound) {
        c.insert("title", component(&self.title));
        if let Some(t) = &self.external_title {
            c.insert("external_title", component(t));
        }
        if !self.can_close_with_escape {
            c.insert("can_close_with_escape", bool_tag(false));
        }
        if !self.pause {
            c.insert("pause", bool_tag(false));
        }
        if self.after_action != DialogAfterAction::Close {
            c.insert("after_action", Tag::String(self.after_action.name().into()));
        }
        if !self.body.is_empty() {
            if self.body.len() == 1 {
                // `ExtraCodecs.compactListCodec` — a single-element list
                // serializes as the element itself.
                c.insert("body", self.body[0].to_tag());
            } else {
                c.insert(
                    "body",
                    Tag::List(List::from(self.body.iter().map(|b| b.to_tag()).collect::<Vec<_>>())),
                );
            }
        }
        if !self.inputs.is_empty() {
            c.insert(
                "inputs",
                Tag::List(List::from(self.inputs.iter().map(|i| i.to_tag()).collect::<Vec<_>>())),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// DialogBody (`body/PlainMessage`, `body/ItemBody`)
// ---------------------------------------------------------------------------

/// `PlainMessage` (`body/PlainMessage`) — `width` defaults 200.
///
/// Two encodings exist: as a `DialogBody` it carries the
/// `minecraft:plain_message` `type` discriminator; as `ItemBody.description`
/// the field's codec is `PlainMessage.CODEC` itself, which encodes the bare
/// `{contents, width?}` compound (oracle case `item_body`).
#[derive(Clone, Debug)]
pub struct PlainMessage {
    pub contents: Text,
    pub width: i32,
}

impl PlainMessage {
    fn to_tag(&self) -> Tag {
        let mut c = Compound::new();
        c.insert("contents", component(&self.contents));
        if self.width != 200 {
            c.insert("width", Tag::Int(self.width));
        }
        Tag::Compound(c)
    }
}

/// `DialogBody` — dispatched on `type` (`item` / `plain_message`).
#[derive(Clone, Debug)]
pub enum DialogBody {
    /// `PlainMessage` — `width` defaults 200.
    PlainMessage { contents: Text, width: i32 },
    /// `ItemBody` — `item` is an `ItemStackTemplate` compound
    /// (`id` + optional `count`/`components`), `description` an optional
    /// `PlainMessage`.
    Item {
        item: Compound,
        description: Option<PlainMessage>,
        show_decorations: bool,
        show_tooltip: bool,
        width: i32,
        height: i32,
    },
}

impl DialogBody {
    fn to_tag(&self) -> Tag {
        let mut c = Compound::new();
        match self {
            DialogBody::PlainMessage { contents, width } => {
                c.insert("type", Tag::String("minecraft:plain_message".into()));
                c.insert("contents", component(contents));
                if *width != 200 {
                    c.insert("width", Tag::Int(*width));
                }
            }
            DialogBody::Item {
                item,
                description,
                show_decorations,
                show_tooltip,
                width,
                height,
            } => {
                c.insert("type", Tag::String("minecraft:item".into()));
                c.insert("item", Tag::Compound(item.clone()));
                if let Some(d) = description {
                    c.insert("description", d.to_tag());
                }
                if !show_decorations {
                    c.insert("show_decorations", bool_tag(false));
                }
                if !show_tooltip {
                    c.insert("show_tooltip", bool_tag(false));
                }
                if *width != 16 {
                    c.insert("width", Tag::Int(*width));
                }
                if *height != 16 {
                    c.insert("height", Tag::Int(*height));
                }
            }
        }
        Tag::Compound(c)
    }
}

// ---------------------------------------------------------------------------
// Input + InputControl (`Input`, `input/* Java`)
// ---------------------------------------------------------------------------

/// `Input` — `key` is a `ParsedTemplate` variable name (bare string).
#[derive(Clone, Debug)]
pub struct DialogInput {
    pub key: String,
    pub control: InputControl,
}

impl DialogInput {
    fn to_tag(&self) -> Tag {
        let mut c = Compound::new();
        c.insert("key", Tag::String(self.key.clone()));
        self.control.write_into(&mut c);
        Tag::Compound(c)
    }
}

/// `SingleOptionInput.Entry` — `id` + optional `display`,
/// `initial` default false. A display-less non-initial entry serializes as a
/// bare string (the `Codec.withAlternative` short form).
#[derive(Clone, Debug)]
pub struct SingleOptionEntry {
    pub id: String,
    pub display: Option<Text>,
    pub initial: bool,
}

/// `InputControl` (`input/*`) — fields are flattened beside `key`/`type`.
#[derive(Clone, Debug)]
pub enum InputControl {
    /// `BooleanInput`.
    Boolean {
        label: Text,
        /// default false
        initial: bool,
        /// default "true"
        on_true: String,
        /// default "false"
        on_false: String,
    },
    /// `TextInput` — `width` 200, `label_visible` true,
    /// `initial` "", `max_length` 32.
    Text {
        width: i32,
        label: Text,
        label_visible: bool,
        initial: String,
        max_length: i32,
        /// `(max_lines, height)`
        multiline: Option<(Option<i32>, Option<i32>)>,
    },
    /// `SingleOptionInput` — `width` 200, `label_visible` true.
    SingleOption {
        width: i32,
        options: Vec<SingleOptionEntry>,
        label: Text,
        label_visible: bool,
    },
    /// `NumberRangeInput` + `RangeInfo` — `label_format`
    /// defaults `"options.generic_value"`.
    NumberRange {
        width: i32,
        label: Text,
        label_format: String,
        start: f32,
        end: f32,
        initial: Option<f32>,
        step: Option<f32>,
    },
}

impl InputControl {
    /// `DialogInput.bool` (`InputScreen.bool` / `DialogInputCustomizable.bool`).
    pub fn toggle(label: Text, initial: bool) -> Self {
        Self::Boolean {
            label,
            initial,
            on_true: "true".into(),
            on_false: "false".into(),
        }
    }

    /// `DialogInput.text`.
    pub fn text(label: Text, max_length: i32) -> Self {
        Self::Text {
            width: 200,
            label,
            label_visible: true,
            initial: String::new(),
            max_length,
            multiline: None,
        }
    }

    /// `DialogInput.singleOption(...).labelVisible(true)`.
    pub fn single_option(label: Text, options: Vec<SingleOptionEntry>) -> Self {
        Self::SingleOption { width: 200, options, label, label_visible: true }
    }

    /// `DialogInput.numberRange` with initial + step.
    pub fn number_range(label: Text, start: f32, end: f32, initial: f32, step: f32) -> Self {
        Self::NumberRange {
            width: 200,
            label,
            label_format: "options.generic_value".into(),
            start,
            end,
            initial: Some(initial),
            step: Some(step),
        }
    }

    fn write_into(&self, c: &mut Compound) {
        match self {
            InputControl::Boolean { label, initial, on_true, on_false } => {
                c.insert("type", Tag::String("minecraft:boolean".into()));
                c.insert("label", component(label));
                if *initial {
                    c.insert("initial", bool_tag(true));
                }
                if on_true != "true" {
                    c.insert("on_true", Tag::String(on_true.clone()));
                }
                if on_false != "false" {
                    c.insert("on_false", Tag::String(on_false.clone()));
                }
            }
            InputControl::Text { width, label, label_visible, initial, max_length, multiline } => {
                c.insert("type", Tag::String("minecraft:text".into()));
                if *width != 200 {
                    c.insert("width", Tag::Int(*width));
                }
                c.insert("label", component(label));
                if !label_visible {
                    c.insert("label_visible", bool_tag(false));
                }
                if !initial.is_empty() {
                    c.insert("initial", Tag::String(initial.clone()));
                }
                if *max_length != 32 {
                    c.insert("max_length", Tag::Int(*max_length));
                }
                if let Some((max_lines, height)) = multiline {
                    let mut m = Compound::new();
                    if let Some(n) = max_lines {
                        m.insert("max_lines", Tag::Int(*n));
                    }
                    if let Some(h) = height {
                        m.insert("height", Tag::Int(*h));
                    }
                    c.insert("multiline", Tag::Compound(m));
                }
            }
            InputControl::SingleOption { width, options, label, label_visible } => {
                c.insert("type", Tag::String("minecraft:single_option".into()));
                if *width != 200 {
                    c.insert("width", Tag::Int(*width));
                }
                let mut list = List::new();
                for e in options {
                    // `SingleOptionInput.Entry.CODEC` is a
                    // `Codec.withAlternative(FULL_CODEC, Codec.STRING, …)`:
                    // the alternative only narrows *decoding*. Encoding always
                    // uses the primary (full) codec, so an entry is a compound
                    // even when it has neither `display` nor `initial`
                    // (oracle case `single_option_short_form`).
                    let mut ec = Compound::new();
                    ec.insert("id", Tag::String(e.id.clone()));
                    if let Some(d) = &e.display {
                        ec.insert("display", component(d));
                    }
                    if e.initial {
                        ec.insert("initial", bool_tag(true));
                    }
                    list.push(Tag::Compound(ec));
                }
                c.insert("options", Tag::List(list));
                c.insert("label", component(label));
                if !label_visible {
                    c.insert("label_visible", bool_tag(false));
                }
            }
            InputControl::NumberRange {
                width,
                label,
                label_format,
                start,
                end,
                initial,
                step,
            } => {
                c.insert("type", Tag::String("minecraft:number_range".into()));
                if *width != 200 {
                    c.insert("width", Tag::Int(*width));
                }
                c.insert("label", component(label));
                if label_format != "options.generic_value" {
                    c.insert("label_format", Tag::String(label_format.clone()));
                }
                c.insert("start", Tag::Float(*start));
                c.insert("end", Tag::Float(*end));
                if let Some(i) = initial {
                    c.insert("initial", Tag::Float(*i));
                }
                if let Some(s) = step {
                    c.insert("step", Tag::Float(*s));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Action (`action/*` + `ClickEvent` value codecs)
// ---------------------------------------------------------------------------

/// `Action` — every variant is a `DIALOG_ACTION_TYPE` registry entry
/// serialized as `{type: <name>, ...fields}`. The "static" ones reuse the
/// `ClickEvent` value `MapCodec`s (field names match `ClickEvent`).
#[derive(Clone, Debug)]
pub enum DialogAction {
    /// `minecraft:open_url` — `url` (`ExtraCodecs.UNTRUSTED_URI`).
    OpenUrl(String),
    /// `minecraft:run_command` — `command` (`ExtraCodecs.CHAT_STRING`).
    RunCommand(String),
    /// `minecraft:suggest_command` — `command`.
    SuggestCommand(String),
    /// `minecraft:change_page` — `page` (positive int).
    ChangePage(i32),
    /// `minecraft:copy_to_clipboard` — `value`.
    CopyToClipboard(String),
    /// `minecraft:show_dialog` — `dialog` holder (inline or id reference).
    ShowDialog(DialogHolder),
    /// `minecraft:custom` — `ClickEvent.Custom` with a materialized payload.
    Custom { id: Identifier, payload: Option<Tag> },
    /// `minecraft:dynamic/run_command` — `CommandTemplate` (`template`).
    DynamicRunCommand(String),
    /// `minecraft:dynamic/custom` — `CustomAll` (`id` + optional `additions`);
    /// the client merges submitted inputs into `additions` before sending
    /// `ServerboundCustomClickActionPacket` back.
    DynamicCustom { id: Identifier, additions: Option<Compound> },
}

impl DialogAction {
    fn to_tag(&self) -> Tag {
        let mut c = Compound::new();
        match self {
            DialogAction::OpenUrl(url) => {
                c.insert("type", Tag::String("minecraft:open_url".into()));
                c.insert("url", Tag::String(url.clone()));
            }
            DialogAction::RunCommand(cmd) => {
                c.insert("type", Tag::String("minecraft:run_command".into()));
                c.insert("command", Tag::String(cmd.clone()));
            }
            DialogAction::SuggestCommand(cmd) => {
                c.insert("type", Tag::String("minecraft:suggest_command".into()));
                c.insert("command", Tag::String(cmd.clone()));
            }
            DialogAction::ChangePage(page) => {
                c.insert("type", Tag::String("minecraft:change_page".into()));
                c.insert("page", Tag::Int(*page));
            }
            DialogAction::CopyToClipboard(value) => {
                c.insert("type", Tag::String("minecraft:copy_to_clipboard".into()));
                c.insert("value", Tag::String(value.clone()));
            }
            DialogAction::ShowDialog(dialog) => {
                c.insert("type", Tag::String("minecraft:show_dialog".into()));
                c.insert("dialog", dialog.to_tag());
            }
            DialogAction::Custom { id, payload } => {
                c.insert("type", Tag::String("minecraft:custom".into()));
                c.insert("id", Tag::String(id_str(id)));
                if let Some(p) = payload {
                    c.insert("payload", p.clone());
                }
            }
            DialogAction::DynamicRunCommand(template) => {
                c.insert("type", Tag::String("minecraft:dynamic/run_command".into()));
                c.insert("template", Tag::String(template.clone()));
            }
            DialogAction::DynamicCustom { id, additions } => {
                c.insert("type", Tag::String("minecraft:dynamic/custom".into()));
                c.insert("id", Tag::String(id_str(id)));
                if let Some(a) = additions {
                    c.insert("additions", Tag::Compound(a.clone()));
                }
            }
        }
        Tag::Compound(c)
    }
}

// ---------------------------------------------------------------------------
// CommonButtonData + ActionButton
// ---------------------------------------------------------------------------

/// `CommonButtonData` — `tooltip` optional, `width` default 150.
#[derive(Clone, Debug)]
pub struct CommonButtonData {
    pub label: Text,
    pub tooltip: Option<Text>,
    pub width: i32,
}

impl CommonButtonData {
    pub fn label(label: Text) -> Self {
        Self { label, tooltip: None, width: 150 }
    }
}

/// `ActionButton` — button map-codec flattened + `action` optional.
#[derive(Clone, Debug)]
pub struct ActionButton {
    pub button: CommonButtonData,
    pub action: Option<DialogAction>,
}

impl ActionButton {
    /// `ActionButton.builder(label).width(w).action(customClick(...))`.
    pub fn new(label: Text, width: i32, tooltip: Option<Text>, action: DialogAction) -> Self {
        Self { button: CommonButtonData { label, tooltip, width }, action: Some(action) }
    }

    fn to_tag(&self) -> Tag {
        let mut c = Compound::new();
        c.insert("label", component(&self.button.label));
        if let Some(t) = &self.button.tooltip {
            c.insert("tooltip", component(t));
        }
        if self.button.width != 150 {
            c.insert("width", Tag::Int(self.button.width));
        }
        if let Some(a) = &self.action {
            c.insert("action", a.to_tag());
        }
        Tag::Compound(c)
    }
}

// ---------------------------------------------------------------------------
// Dialog types (`DialogTypes.bootstrap`)
// ---------------------------------------------------------------------------

/// `Holder<Dialog>` (`Dialog.CODEC` — `RegistryFileCodec`): an inline dialog
/// serializes as its compound; a registry reference serializes as the bare
/// `minecraft:<id>` string.
#[derive(Clone, Debug)]
pub enum DialogHolder {
    Id(Identifier),
    Inline(Box<Dialog>),
}

impl DialogHolder {
    fn to_tag(&self) -> Tag {
        match self {
            DialogHolder::Id(id) => Tag::String(id_str(id)),
            DialogHolder::Inline(d) => d.to_tag(),
        }
    }
}

/// `HolderSet<Dialog>` (`Dialog.LIST_CODEC` — `RegistryCodecs.homogeneousList`):
/// a tag reference serializes as `"#namespace:tag"`, a named set as a list of
/// id strings, and inline holders as compounds.
#[derive(Clone, Debug)]
pub enum DialogHolderSet {
    /// `#minecraft:quick_actions` — always serialize the tag reference even
    /// when the set is empty (the builtin `custom_options`/`quick_actions`
    /// dialogs rely on exactly this).
    TagPath(Identifier),
    Ids(Vec<Identifier>),
    Inline(Vec<Dialog>),
}

impl DialogHolderSet {
    fn to_tag(&self) -> Tag {
        match self {
            DialogHolderSet::TagPath(id) => Tag::String(format!("#{id}")),
            DialogHolderSet::Ids(ids) => Tag::List(List::from(
                ids.iter().map(|i| Tag::String(id_str(i))).collect::<Vec<_>>(),
            )),
            DialogHolderSet::Inline(ds) => Tag::List(List::from(
                ds.iter().map(|d| d.to_tag()).collect::<Vec<_>>(),
            )),
        }
    }
}

/// `Dialog` — `DIRECT_CODEC` dispatch: `{type: <kind>, <fields>}` with the
/// `CommonDialogData` fields inlined first (vanilla `MapCodec` group order).
#[derive(Clone, Debug)]
pub enum Dialog {
    /// `minecraft:notice` — `action` defaults to a 150-wide
    /// `gui.ok` button with no action (omitted when equal).
    Notice { common: CommonDialogData, action: Option<ActionButton> },
    /// `minecraft:server_links`.
    ServerLinks {
        common: CommonDialogData,
        exit_action: Option<ActionButton>,
        columns: i32,
        button_width: i32,
    },
    /// `minecraft:dialog_list`.
    DialogList {
        common: CommonDialogData,
        dialogs: DialogHolderSet,
        exit_action: Option<ActionButton>,
        columns: i32,
        button_width: i32,
    },
    /// `minecraft:multi_action`.
    MultiAction {
        common: CommonDialogData,
        actions: Vec<ActionButton>,
        exit_action: Option<ActionButton>,
        columns: i32,
    },
    /// `minecraft:confirmation`.
    Confirmation {
        common: CommonDialogData,
        yes: ActionButton,
        no: ActionButton,
    },
}

impl Dialog {
    /// `DIRECT_CODEC` encode — `{type: <name>, ...record fields}` in codec
    /// declaration order.
    pub fn to_tag(&self) -> Tag {
        let mut c = Compound::new();
        match self {
            Dialog::Notice { common, action } => {
                c.insert("type", Tag::String("minecraft:notice".into()));
                common.write_into(&mut c);
                // `optionalFieldOf("action", DEFAULT_ACTION)` — omit iff equal
                // to the default ActionButton (label gui.ok, width 150, no
                // action).
                let is_default = action
                    .as_ref()
                    .map(|a| {
                        a.action.is_none() && a.button.width == 150 && a.button.tooltip.is_none()
                    })
                    .unwrap_or(true);
                if !is_default {
                    if let Some(a) = action {
                        c.insert("action", a.to_tag());
                    }
                }
            }
            Dialog::ServerLinks { common, exit_action, columns, button_width } => {
                c.insert("type", Tag::String("minecraft:server_links".into()));
                common.write_into(&mut c);
                if let Some(a) = exit_action {
                    c.insert("exit_action", a.to_tag());
                }
                if *columns != 2 {
                    c.insert("columns", Tag::Int(*columns));
                }
                if *button_width != 150 {
                    c.insert("button_width", Tag::Int(*button_width));
                }
            }
            Dialog::DialogList { common, dialogs, exit_action, columns, button_width } => {
                c.insert("type", Tag::String("minecraft:dialog_list".into()));
                common.write_into(&mut c);
                c.insert("dialogs", dialogs.to_tag());
                if let Some(a) = exit_action {
                    c.insert("exit_action", a.to_tag());
                }
                if *columns != 2 {
                    c.insert("columns", Tag::Int(*columns));
                }
                if *button_width != 150 {
                    c.insert("button_width", Tag::Int(*button_width));
                }
            }
            Dialog::MultiAction { common, actions, exit_action, columns } => {
                c.insert("type", Tag::String("minecraft:multi_action".into()));
                common.write_into(&mut c);
                c.insert(
                    "actions",
                    Tag::List(List::from(
                        actions.iter().map(|a| a.to_tag()).collect::<Vec<_>>(),
                    )),
                );
                if let Some(a) = exit_action {
                    c.insert("exit_action", a.to_tag());
                }
                if *columns != 2 {
                    c.insert("columns", Tag::Int(*columns));
                }
            }
            Dialog::Confirmation { common, yes, no } => {
                c.insert("type", Tag::String("minecraft:confirmation".into()));
                common.write_into(&mut c);
                c.insert("yes", yes.to_tag());
                c.insert("no", no.to_tag());
            }
        }
        Tag::Compound(c)
    }

    /// The inline holder form for `ClientboundShowDialogPacket` —
    /// `RegistryFileCodec` wraps the dialog as an inline compound.
    pub fn to_holder_tag(&self) -> Tag {
        self.to_tag()
    }

    /// Network payload bytes (`NbtIo.writeAnyTag`: id byte + payload).
    pub fn encode_network(&self) -> Vec<u8> {
        let mut out = Vec::new();
        mc_nbt::binary::write_network(&self.to_holder_tag(), &mut out)
            .expect("dialog NBT encode cannot fail on in-memory data");
        out
    }
}
