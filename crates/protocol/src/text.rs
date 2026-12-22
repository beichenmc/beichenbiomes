//! Text components serialized as NBT (`ComponentSerialization.STREAM_CODEC`,
//! `net.minecraft.network.chat.ComponentSerialization`). A plain literal with
//! no style or siblings encodes as an NBT `String` (`tryCollapseToString`);
//! anything else is a compound whose fields merge contents + `extra` + flat
//! style keys — exactly the vanilla `NbtOps` (non-compressing) shape.
//!
//! `text` field is emitted *without* a `"type"` key (fuzzy codec), matching
//! vanilla component NBT (e.g. `{text:"hi",color:"red"}`).

use mc_nbt::{Compound, List, Tag};

use crate::{Decode, DecodeError, Encode, Identifier, NestGuard, read_utf8, write_utf8};

thread_local! {
    /// Open `Text::from_nbt` frames on this thread.
    static TEXT_NEST: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
/// Nesting cap for `Text::from_nbt` frames on one thread. A Text level is two
/// NBT compounds or lists on the wire (the `extra` list and its compound), so
/// the NBT depth limit `NbtAccounter` (512) admits
/// 256 levels; this is that limit in Text terms. Debug frames cost about 18.5
/// KiB per level, so 256 levels fit the 16 MiB decode stack with room to spare.
pub(crate) const MAX_TEXT_NEST: u32 = 256;

/// A text component: content + style + siblings (`Component`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Text {
    pub content: TextContent,
    pub style: Style,
    /// `extra` siblings (`getSiblings`); absent when empty.
    pub extra: Vec<Text>,
}

/// `ComponentContents` variants; `Raw` preserves any compound we don't model
/// so re-encoding round-trips (fields are stored verbatim inside the compound).
#[derive(Clone, Debug, PartialEq)]
pub enum TextContent {
    /// `text: "..."` — `PlainTextContents`. Default (empty string).
    Text(String),
    /// `translate`, `fallback?`, `with: [args]` — `TranslatableContents`.
    /// Args are `Tag` for NBT primitives or nested `Text` for components.
    Translatable { key: String, fallback: Option<String>, args: Vec<TextArg> },
    /// `keybind: "..."` — `KeybindContents`.
    Keybind(String),
    /// `score: {name, objective, value?}` — `ScoreContents`.
    Score { name: String, objective: String, value: Option<String> },
    /// `selector: "..."`, `separator?` — `SelectorContents`.
    Selector { selector: String, separator: Option<Box<Text>> },
    /// `nbt`, `interpret?`, `separator?`, `source` — `NbtContents`.
    /// `source` is `Entity(selector)`/`Block(x,y,z)`/`Storage(id)`.
    Nbt {
        path: String,
        interpret: bool,
        separator: Option<Box<Text>>,
        source: NbtDataSource,
    },
    /// `object` with an `AtlasSprite` info — the FLAT vanilla compound
    /// `{sprite: "minecraft:item/clock_00"}`, plus `atlas` when it is not the
    /// default `minecraft:blocks` (`AtlasSprite`,
    /// `vanilla-reference`).
    ObjectSprite {
        /// `AtlasSprite.atlas` — `optionalFieldOf("atlas", AtlasIds.BLOCKS)`.
        atlas: Identifier,
        /// `AtlasSprite.sprite` — the required sprite key.
        sprite: Identifier,
        /// `ObjectContents.fallback` (`ObjectContents`).
        fallback: Option<Box<Text>>,
    },
    /// `object` with a `PlayerSprite` info — `{player: <ResolvableProfile>}`,
    /// plus `hat` when false (`PlayerSprite`; `hat` is
    /// `Codec.BOOL.optionalFieldOf("hat", true)`, so the default is omitted).
    ObjectPlayer {
        player: Box<crate::item::ResolvableProfile>,
        hat: bool,
        /// `ObjectContents.fallback`.
        fallback: Option<Box<Text>>,
    },
    /// Any other contents: raw compound stored verbatim (fields merged at
    /// encode time). Keeps round-trip fidelity for content types we do not
    /// model (and for `type`-tagged input).
    Raw(Compound),
}

impl Default for TextContent {
    fn default() -> Self {
        Self::Text(String::new())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum NbtDataSource {
    Entity(String),
    Block(i32, i32, i32),
    Storage(Identifier),
}

/// A `with` argument: NBT primitive or nested component (`TranslatableContents`
/// ARG_CODEC — `Either<primitive, Component>`).
#[derive(Clone, Debug, PartialEq)]
pub enum TextArg {
    Primitive(Tag),
    Component(Box<Text>),
}

/// `Style` — all fields optional; absent fields are omitted from the NBT.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Style {
    /// Named color or `#rrggbb` (`TextColor` serialized as string).
    pub color: Option<TextColor>,
    /// `shadow_color` — packed ARGB int (0xAARRGGBB).
    pub shadow_color: Option<i32>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underlined: Option<bool>,
    pub strikethrough: Option<bool>,
    pub obfuscated: Option<bool>,
    pub click_event: Option<ClickEvent>,
    pub hover_event: Option<HoverEvent>,
    pub insertion: Option<String>,
    /// `font` — resource font id only (`FontDescription.Resource`).
    pub font: Option<Identifier>,
}

impl Style {
    pub fn is_empty(&self) -> bool {
        self == &Style::default()
    }
}

/// `TextColor`: named legacy color or RGB value, serialized as `"red"` or
/// `"#rrggbb"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextColor {
    /// One of the 16 legacy color names (lower-case name stored).
    Named(&'static str, u32),
    /// Raw RGB value serialized as `#rrggbb`.
    Rgb(u32),
}

/// Legacy chat colors by index, `net.minecraft.ChatFormatting` 0..16.
pub const LEGACY_COLORS: [(&str, u32); 16] = [
    ("black", 0x000000),
    ("dark_blue", 0x0000aa),
    ("dark_green", 0x00aa00),
    ("dark_aqua", 0x00aaaa),
    ("dark_red", 0xaa0000),
    ("dark_purple", 0xaa00aa),
    ("gold", 0xffaa00),
    ("gray", 0xaaaaaa),
    ("dark_gray", 0x555555),
    ("blue", 0x5555ff),
    ("green", 0x55ff55),
    ("aqua", 0x55ffff),
    ("red", 0xff5555),
    ("light_purple", 0xff55ff),
    ("yellow", 0xffff55),
    ("white", 0xffffff),
];

impl TextColor {
    pub fn named(name: &'static str) -> Option<Self> {
        LEGACY_COLORS.iter().find(|(n, _)| *n == name).map(|(n, v)| TextColor::Named(n, *v))
    }
    pub fn rgb(rgb: u32) -> Self {
        TextColor::Rgb(rgb & 0xffffff)
    }
    pub fn value(self) -> u32 {
        match self {
            TextColor::Named(_, v) | TextColor::Rgb(v) => v,
        }
    }
    /// `TextColor.serialize` — name or `#rrggbb`.
    pub fn serialize(self) -> String {
        match self {
            TextColor::Named(name, _) => name.to_string(),
            TextColor::Rgb(v) => format!("#{v:06X}"),
        }
    }
    /// `TextColor.parseColor` — `#rrggbb` or a named color.
    pub fn parse(s: &str) -> Option<Self> {
        if let Some(hex) = s.strip_prefix('#') {
            let v = u32::from_str_radix(hex, 16).ok()?;
            if v <= 0xffffff { Some(TextColor::Rgb(v)) } else { None }
        } else {
            LEGACY_COLORS.iter().find(|(n, _)| *n == s.to_ascii_lowercase()).map(|(n, v)| TextColor::Named(n, *v))
        }
    }
}

/// `ClickEvent` — encoded as `click_event: {action: "...", ...fields}`.
#[derive(Clone, Debug, PartialEq)]
pub enum ClickEvent {
    /// `{action:"open_url", url}`
    OpenUrl(String),
    /// `{action:"open_file", path}` — not allowed from server but kept for completeness.
    OpenFile(String),
    /// `{action:"run_command", command}`
    RunCommand(String),
    /// `{action:"suggest_command", command}`
    SuggestCommand(String),
    /// `{action:"show_dialog", dialog}` — dialog data as an NBT `Tag`.
    ShowDialog(Tag),
    /// `{action:"change_page", page}`
    ChangePage(i32),
    /// `{action:"copy_to_clipboard", value}`
    CopyToClipboard(String),
    /// `{action:"custom", id, payload?}` — payload is an NBT `Tag`.
    Custom { id: Identifier, payload: Option<Tag> },
    /// Unknown/foreign action — raw compound (contains its own `action` key).
    Raw(Compound),
}

/// `HoverEvent` — `hover_event: {action: "...", ...}`.
#[derive(Clone, Debug, PartialEq)]
pub enum HoverEvent {
    /// `{action:"show_text", value: <component>}`
    ShowText(Box<Text>),
    /// `{action:"show_item", id, count?, components?}` — raw NBT of an
    /// `ItemStackTemplate`: `{id:"minecraft:stone", count:1, components:{...}}`.
    ShowItem(Compound),
    /// `{action:"show_entity", id, uuid, name?}` — `id` is the entity type
    /// resource location, `uuid` the int-array UUID form.
    ShowEntity { entity_type: Identifier, uuid: Uuid, name: Option<Box<Text>> },
    /// Unknown action — raw compound.
    Raw(Compound),
}

use uuid::Uuid;

impl Text {
    pub fn literal(s: impl Into<String>) -> Self {
        Text { content: TextContent::Text(s.into()), ..Default::default() }
    }
    pub fn translatable(key: impl Into<String>) -> Self {
        Text { content: TextContent::Translatable { key: key.into(), fallback: None, args: Vec::new() }, ..Default::default() }
    }
    /// `translatable` with component args (`with: [...]`).
    pub fn translatable_with(key: impl Into<String>, args: Vec<Text>) -> Self {
        Text {
            content: TextContent::Translatable {
                key: key.into(),
                fallback: None,
                args: args.into_iter().map(|t| TextArg::Component(Box::new(t))).collect(),
            },
            ..Default::default()
        }
    }
    pub fn fallback(mut self, s: impl Into<String>) -> Self {
        if let TextContent::Translatable { fallback, .. } = &mut self.content {
            *fallback = Some(s.into());
        }
        self
    }
    pub fn arg(mut self, arg: TextArg) -> Self {
        if let TextContent::Translatable { args, .. } = &mut self.content {
            args.push(arg);
        }
        self
    }
    pub fn color(mut self, color: TextColor) -> Self {
        self.style.color = Some(color);
        self
    }
    /// Named legacy color helper, e.g. `Text::literal("x").named("gold")`.
    pub fn named(self, name: &'static str) -> Self {
        match TextColor::named(name) {
            Some(c) => self.color(c),
            None => self,
        }
    }
    pub fn rgb(self, rgb: u32) -> Self {
        self.color(TextColor::Rgb(rgb))
    }
    pub fn bold(mut self) -> Self {
        self.style.bold = Some(true);
        self
    }
    pub fn italic(mut self) -> Self {
        self.style.italic = Some(true);
        self
    }
    pub fn underlined(mut self) -> Self {
        self.style.underlined = Some(true);
        self
    }
    pub fn strikethrough(mut self) -> Self {
        self.style.strikethrough = Some(true);
        self
    }
    pub fn obfuscated(mut self) -> Self {
        self.style.obfuscated = Some(true);
        self
    }
    pub fn not_italic(mut self) -> Self {
        self.style.italic = Some(false);
        self
    }
    pub fn click(mut self, event: ClickEvent) -> Self {
        self.style.click_event = Some(event);
        self
    }
    pub fn hover(mut self, event: HoverEvent) -> Self {
        self.style.hover_event = Some(event);
        self
    }
    pub fn insertion(mut self, s: impl Into<String>) -> Self {
        self.style.insertion = Some(s.into());
        self
    }
    /// `append` — push a sibling (`extra`).
    pub fn then(mut self, sibling: Text) -> Self {
        self.extra.push(sibling);
        self
    }

    /// Plain string of this component, as vanilla `Component.getString()` under
    /// the default `en_us` language: contents in order, then siblings, style
    /// dropped. A translatable uses the vanilla template for its key
    /// (`mc_data::lang::en_us`, else `fallback`, else the key itself) formatted
    /// by [`format_translation`]. Score contents yield their stored `value`;
    /// selector, NBT, object, keybind and unmodelled contents contribute
    /// nothing, since they resolve only against a live game.
    pub fn to_plain(&self) -> String {
        let mut out = String::new();
        self.push_plain(&mut out);
        out
    }

    fn push_plain(&self, out: &mut String) {
        match &self.content {
            TextContent::Text(s) => out.push_str(s),
            TextContent::Translatable { key, fallback, args } => {
                let template = mc_data::lang::en_us(key).or(fallback.as_deref()).unwrap_or(key);
                let args: Vec<String> = args.iter().map(arg_plain).collect();
                out.push_str(&format_translation(template, &args));
            }
            TextContent::Score { value: Some(v), .. } => out.push_str(v),
            _ => {}
        }
        for sibling in &self.extra {
            sibling.push_plain(out);
        }
    }

    /// Vanilla `tryCollapseToString`: plain text, empty style, no siblings.
    fn collapse_to_string(&self) -> Option<&str> {
        match (&self.content, self.extra.is_empty(), self.style.is_empty()) {
            (TextContent::Text(s), true, true) => Some(s),
            _ => None,
        }
    }

    /// Encode to the NBT form used by `ComponentSerialization.CODEC` over
    /// `NbtOps` (compressMaps=false → fuzzy codec, no `type` key).
    pub fn to_nbt(&self) -> Tag {
        if let Some(s) = self.collapse_to_string() {
            return Tag::String(s.to_string());
        }
        let mut c = Compound::new();
        encode_contents(&self.content, &mut c);
        if !self.extra.is_empty() {
            c.insert(String::from("extra"), Tag::List(List::from_vec(self.extra.iter().map(|e| e.to_nbt()).collect())));
        }
        encode_style(&self.style, &mut c);
        Tag::Compound(c)
    }

    /// Decode a network component tag (`readWithCodec` over `NbtOps`).
    pub fn from_nbt(tag: &Tag) -> Result<Text, DecodeError> {
        let _nest = NestGuard::enter(&TEXT_NEST, MAX_TEXT_NEST, "text component")?;
        match tag {
            // NbtOps already distinguishes strings from compounds. Re-parsing a
            // literal here silently rewrites JSON-shaped names on world reload.
            Tag::String(s) => Ok(Text::literal(s.clone())),
            Tag::List(list) => {
                // `Codec.either(STRING, nonEmptyList(component))`: a list is a
                // sequence of components merged via `createFromList`.
                let mut iter = list.iter();
                let Some(first) = iter.next() else {
                    return Err(DecodeError::Other("empty component list".into()));
                };
                let mut head = Text::from_nbt(first)?;
                for t in iter {
                    head.extra.push(Text::from_nbt(t)?);
                }
                Ok(head)
            }
            Tag::Compound(c) => decode_compound(c),
            other => Err(DecodeError::BadNbtRoot { expected: "string/list/compound", found: format!("{other:?}") }),
        }
    }

    /// Stream the network NBT representation (`NbtIo.writeAnyTag`) directly into `out`
    /// without constructing an intermediate `mc_nbt::Compound` DOM.
    ///
    /// Output is guaranteed byte-identical to `mc_nbt::write_network(&self.to_nbt(), out)`.
    pub fn write_network_direct(&self, out: &mut Vec<u8>) {
        if let Some(s) = self.collapse_to_string() {
            out.push(mc_nbt::tag_id::STRING);
            let _ = mc_nbt::mutf8::write_utf(out, s);
            return;
        }
        // `TextContent::Raw` can carry keys colliding with `extra`/style keys,
        // so fall back to `to_nbt()` when present to preserve exact IndexMap overwrite semantics.
        if matches!(self.content, TextContent::Raw(_)) {
            let tag = self.to_nbt();
            let _ = mc_nbt::write_network(&tag, out);
            return;
        }
        out.push(mc_nbt::tag_id::COMPOUND);
        write_text_compound_payload(self, out);
    }

    /// Wire encode: network NBT form (`TRUSTED_STREAM_CODEC` shape).
    pub fn encode_wire(&self, out: &mut Vec<u8>) {
        self.write_network_direct(out);
    }

    /// Wire decode.
    pub fn decode_wire(r: &mut &[u8]) -> Result<Text, DecodeError> {
        let tag = mc_nbt::read_network(r).map_err(|e| DecodeError::Nbt(format!("{e:?}")))?;
        Text::from_nbt(&tag)
    }
}

impl Encode for Text {
    fn encode(&self, out: &mut Vec<u8>) {
        self.encode_wire(out);
    }
}
impl<'a> Decode<'a> for Text {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Self::decode_wire(r)
    }
}

// ---------------------------------------------------------------------------
// Standalone `Style` network helpers
// (`Style.Serializer.TRUSTED_STREAM_CODEC` = `fromCodecWithRegistriesTrusted`
// over the Style `Codec` → the same NBT compound shape).
// ---------------------------------------------------------------------------

/// Encode a `Style` as its NBT compound network form (the value written by
/// `Style.Serializer.TRUSTED_STREAM_CODEC` for `StyledFormat` and
/// `ChatTypeDecoration`).
pub fn encode_style_nbt(style: &Style, out: &mut Vec<u8>) {
    out.push(mc_nbt::tag_id::COMPOUND);
    write_style_fields(style, out);
    out.push(mc_nbt::tag_id::END);
}

#[inline]
fn write_nbt_ascii_key(tag_id: u8, key: &'static str, out: &mut Vec<u8>) {
    out.push(tag_id);
    out.extend_from_slice(&(key.len() as u16).to_be_bytes());
    out.extend_from_slice(key.as_bytes());
}

#[inline]
fn write_nbt_str_field(key: &'static str, value: &str, out: &mut Vec<u8>) {
    write_nbt_ascii_key(mc_nbt::tag_id::STRING, key, out);
    let _ = mc_nbt::mutf8::write_utf(out, value);
}

#[inline]
fn write_nbt_byte_field(key: &'static str, value: i8, out: &mut Vec<u8>) {
    write_nbt_ascii_key(mc_nbt::tag_id::BYTE, key, out);
    out.push(value as u8);
}

#[inline]
fn write_nbt_int_field(key: &'static str, value: i32, out: &mut Vec<u8>) {
    write_nbt_ascii_key(mc_nbt::tag_id::INT, key, out);
    out.extend_from_slice(&value.to_be_bytes());
}

#[inline]
fn write_nbt_identifier_value(id: &Identifier, out: &mut Vec<u8>) {
    let total = id.namespace.len() + 1 + id.path.len();
    if id.namespace.is_ascii() && id.path.is_ascii() && total <= u16::MAX as usize {
        out.extend_from_slice(&(total as u16).to_be_bytes());
        out.extend_from_slice(id.namespace.as_bytes());
        out.push(b':');
        out.extend_from_slice(id.path.as_bytes());
    } else {
        let s = id.to_string();
        let _ = mc_nbt::mutf8::write_utf(out, &s);
    }
}

#[inline]
fn write_nbt_color_value(color: TextColor, out: &mut Vec<u8>) {
    match color {
        TextColor::Named(name, _) => {
            out.extend_from_slice(&(name.len() as u16).to_be_bytes());
            out.extend_from_slice(name.as_bytes());
        }
        TextColor::Rgb(v) if v <= 0x00ff_ffff => {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            let buf = [
                b'#',
                HEX[((v >> 20) & 0xF) as usize],
                HEX[((v >> 16) & 0xF) as usize],
                HEX[((v >> 12) & 0xF) as usize],
                HEX[((v >> 8) & 0xF) as usize],
                HEX[((v >> 4) & 0xF) as usize],
                HEX[(v & 0xF) as usize],
            ];
            out.extend_from_slice(&(7u16).to_be_bytes());
            out.extend_from_slice(&buf);
        }
        TextColor::Rgb(_) => {
            let s = color.serialize();
            let _ = mc_nbt::mutf8::write_utf(out, &s);
        }
    }
}

/// True iff `text.to_nbt()` produces a single-entry compound `{"": <v>}` that
/// vanilla's heterogeneous `ListTag.wrapIfNeeded` double-wraps.
fn is_single_empty_key_compound(text: &Text) -> bool {
    match &text.content {
        TextContent::Raw(c) => text.extra.is_empty() && text.style.is_empty() && c.len() == 1 && c.contains_key(""),
        _ => false,
    }
}

fn write_text_field(key: &'static str, text: &Text, out: &mut Vec<u8>) {
    if let Some(s) = text.collapse_to_string() {
        write_nbt_str_field(key, s, out);
    } else if matches!(text.content, TextContent::Raw(_)) {
        let tag = text.to_nbt();
        write_nbt_ascii_key(tag.id(), key, out);
        let _ = mc_nbt::binary::write_tag_payload(&tag, out);
    } else {
        write_nbt_ascii_key(mc_nbt::tag_id::COMPOUND, key, out);
        write_text_compound_payload(text, out);
    }
}

fn write_text_list_payload(items: &[Text], out: &mut Vec<u8>) {
    let mut element_id = 0u8;
    for item in items {
        let id = if item.collapse_to_string().is_some() {
            mc_nbt::tag_id::STRING
        } else {
            mc_nbt::tag_id::COMPOUND
        };
        if element_id == 0 {
            element_id = id;
        } else if element_id != id {
            element_id = mc_nbt::tag_id::COMPOUND;
            break;
        }
    }
    out.push(element_id);
    out.extend_from_slice(&(items.len() as i32).to_be_bytes());
    if element_id == mc_nbt::tag_id::STRING {
        for item in items {
            let s = item.collapse_to_string().expect("homogeneous string list");
            let _ = mc_nbt::mutf8::write_utf(out, s);
        }
    } else {
        for item in items {
            if let Some(s) = item.collapse_to_string() {
                // Heterogeneous list wrap: `{"": <string>}`
                out.push(mc_nbt::tag_id::STRING);
                out.extend_from_slice(&0u16.to_be_bytes());
                let _ = mc_nbt::mutf8::write_utf(out, s);
                out.push(mc_nbt::tag_id::END);
            } else if is_single_empty_key_compound(item) {
                let tag = item.to_nbt();
                out.push(tag.id());
                out.extend_from_slice(&0u16.to_be_bytes());
                let _ = mc_nbt::binary::write_tag_payload(&tag, out);
                out.push(mc_nbt::tag_id::END);
            } else if matches!(item.content, TextContent::Raw(_)) {
                let tag = item.to_nbt();
                let _ = mc_nbt::binary::write_tag_payload(&tag, out);
            } else {
                write_text_compound_payload(item, out);
            }
        }
    }
}

fn write_text_args_list_payload(args: &[TextArg], out: &mut Vec<u8>) {
    let mut element_id = 0u8;
    for arg in args {
        let id = match arg {
            TextArg::Primitive(t) => t.id(),
            TextArg::Component(t) => {
                if t.collapse_to_string().is_some() {
                    mc_nbt::tag_id::STRING
                } else {
                    mc_nbt::tag_id::COMPOUND
                }
            }
        };
        if element_id == 0 {
            element_id = id;
        } else if element_id != id {
            element_id = mc_nbt::tag_id::COMPOUND;
            break;
        }
    }
    out.push(element_id);
    out.extend_from_slice(&(args.len() as i32).to_be_bytes());
    for arg in args {
        if element_id != mc_nbt::tag_id::COMPOUND {
            match arg {
                TextArg::Primitive(t) => {
                    let _ = mc_nbt::binary::write_tag_payload(t, out);
                }
                TextArg::Component(t) => {
                    let s = t.collapse_to_string().expect("homogeneous non-compound list");
                    let _ = mc_nbt::mutf8::write_utf(out, s);
                }
            }
        } else {
            match arg {
                TextArg::Primitive(t) => {
                    let needs_wrap = !matches!(t, Tag::Compound(c) if !(c.len() == 1 && c.contains_key("")));
                    if needs_wrap {
                        out.push(t.id());
                        if t.id() != mc_nbt::tag_id::END {
                            out.extend_from_slice(&0u16.to_be_bytes());
                            let _ = mc_nbt::binary::write_tag_payload(t, out);
                        }
                        out.push(mc_nbt::tag_id::END);
                    } else {
                        let _ = mc_nbt::binary::write_tag_payload(t, out);
                    }
                }
                TextArg::Component(t) => {
                    if let Some(s) = t.collapse_to_string() {
                        out.push(mc_nbt::tag_id::STRING);
                        out.extend_from_slice(&0u16.to_be_bytes());
                        let _ = mc_nbt::mutf8::write_utf(out, s);
                        out.push(mc_nbt::tag_id::END);
                    } else if is_single_empty_key_compound(t) {
                        let tag = t.to_nbt();
                        out.push(tag.id());
                        out.extend_from_slice(&0u16.to_be_bytes());
                        let _ = mc_nbt::binary::write_tag_payload(&tag, out);
                        out.push(mc_nbt::tag_id::END);
                    } else if matches!(t.content, TextContent::Raw(_)) {
                        let tag = t.to_nbt();
                        let _ = mc_nbt::binary::write_tag_payload(&tag, out);
                    } else {
                        write_text_compound_payload(t, out);
                    }
                }
            }
        }
    }
}

fn write_text_compound_payload(text: &Text, out: &mut Vec<u8>) {
    match &text.content {
        TextContent::Text(s) => {
            write_nbt_str_field("text", s, out);
        }
        TextContent::Translatable { key, fallback, args } => {
            write_nbt_str_field("translate", key, out);
            if let Some(f) = fallback {
                write_nbt_str_field("fallback", f, out);
            }
            if !args.is_empty() {
                write_nbt_ascii_key(mc_nbt::tag_id::LIST, "with", out);
                write_text_args_list_payload(args, out);
            }
        }
        TextContent::Keybind(k) => {
            write_nbt_str_field("keybind", k, out);
        }
        TextContent::Score { name, objective, value } => {
            write_nbt_ascii_key(mc_nbt::tag_id::COMPOUND, "score", out);
            write_nbt_str_field("name", name, out);
            write_nbt_str_field("objective", objective, out);
            if let Some(v) = value {
                write_nbt_str_field("value", v, out);
            }
            out.push(mc_nbt::tag_id::END);
        }
        TextContent::Selector { selector, separator } => {
            write_nbt_str_field("selector", selector, out);
            if let Some(sep) = separator {
                write_text_field("separator", sep, out);
            }
        }
        TextContent::Nbt { path, interpret, separator, source } => {
            write_nbt_str_field("nbt", path, out);
            if *interpret {
                write_nbt_byte_field("interpret", 1, out);
            }
            if let Some(sep) = separator {
                write_text_field("separator", sep, out);
            }
            match source {
                NbtDataSource::Entity(sel) => write_nbt_str_field("entity", sel, out),
                NbtDataSource::Block(x, y, z) => {
                    let s = format!("{x} {y} {z}");
                    write_nbt_str_field("block", &s, out);
                }
                NbtDataSource::Storage(id) => {
                    write_nbt_ascii_key(mc_nbt::tag_id::STRING, "storage", out);
                    write_nbt_identifier_value(id, out);
                }
            }
        }
        TextContent::ObjectSprite { atlas, sprite, fallback } => {
            if !(atlas.namespace == "minecraft" && atlas.path == "blocks") {
                write_nbt_ascii_key(mc_nbt::tag_id::STRING, "atlas", out);
                write_nbt_identifier_value(atlas, out);
            }
            write_nbt_ascii_key(mc_nbt::tag_id::STRING, "sprite", out);
            write_nbt_identifier_value(sprite, out);
            if let Some(f) = fallback {
                write_text_field("fallback", f, out);
            }
        }
        TextContent::ObjectPlayer { player, hat, fallback } => {
            let ptag = player.to_nbt();
            write_nbt_ascii_key(ptag.id(), "player", out);
            let _ = mc_nbt::binary::write_tag_payload(&ptag, out);
            if !hat {
                write_nbt_byte_field("hat", 0, out);
            }
            if let Some(f) = fallback {
                write_text_field("fallback", f, out);
            }
        }
        TextContent::Raw(_) => unreachable!("Raw handled by caller"),
    }
    if !text.extra.is_empty() {
        write_nbt_ascii_key(mc_nbt::tag_id::LIST, "extra", out);
        write_text_list_payload(&text.extra, out);
    }
    write_style_fields(&text.style, out);
    out.push(mc_nbt::tag_id::END);
}

fn write_style_fields(style: &Style, out: &mut Vec<u8>) {
    if let Some(color) = style.color {
        write_nbt_ascii_key(mc_nbt::tag_id::STRING, "color", out);
        write_nbt_color_value(color, out);
    }
    if let Some(argb) = style.shadow_color {
        write_nbt_int_field("shadow_color", argb, out);
    }
    if let Some(v) = style.bold {
        write_nbt_byte_field("bold", v as i8, out);
    }
    if let Some(v) = style.italic {
        write_nbt_byte_field("italic", v as i8, out);
    }
    if let Some(v) = style.underlined {
        write_nbt_byte_field("underlined", v as i8, out);
    }
    if let Some(v) = style.strikethrough {
        write_nbt_byte_field("strikethrough", v as i8, out);
    }
    if let Some(v) = style.obfuscated {
        write_nbt_byte_field("obfuscated", v as i8, out);
    }
    if let Some(ev) = &style.click_event {
        write_nbt_ascii_key(mc_nbt::tag_id::COMPOUND, "click_event", out);
        write_click_event_payload(ev, out);
    }
    if let Some(ev) = &style.hover_event {
        write_nbt_ascii_key(mc_nbt::tag_id::COMPOUND, "hover_event", out);
        write_hover_event_payload(ev, out);
    }
    if let Some(s) = &style.insertion {
        write_nbt_str_field("insertion", s, out);
    }
    if let Some(f) = &style.font {
        write_nbt_ascii_key(mc_nbt::tag_id::STRING, "font", out);
        write_nbt_identifier_value(f, out);
    }
}

fn write_click_event_payload(ev: &ClickEvent, out: &mut Vec<u8>) {
    match ev {
        ClickEvent::OpenUrl(url) => {
            write_nbt_str_field("action", "open_url", out);
            write_nbt_str_field("url", url, out);
            out.push(mc_nbt::tag_id::END);
        }
        ClickEvent::OpenFile(path) => {
            write_nbt_str_field("action", "open_file", out);
            write_nbt_str_field("path", path, out);
            out.push(mc_nbt::tag_id::END);
        }
        ClickEvent::RunCommand(cmd) => {
            write_nbt_str_field("action", "run_command", out);
            write_nbt_str_field("command", cmd, out);
            out.push(mc_nbt::tag_id::END);
        }
        ClickEvent::SuggestCommand(cmd) => {
            write_nbt_str_field("action", "suggest_command", out);
            write_nbt_str_field("command", cmd, out);
            out.push(mc_nbt::tag_id::END);
        }
        ClickEvent::ShowDialog(tag) => {
            write_nbt_str_field("action", "show_dialog", out);
            out.push(tag.id());
            if tag.id() != mc_nbt::tag_id::END {
                out.extend_from_slice(&(6u16).to_be_bytes());
                out.extend_from_slice(b"dialog");
                let _ = mc_nbt::binary::write_tag_payload(tag, out);
            }
            out.push(mc_nbt::tag_id::END);
        }
        ClickEvent::ChangePage(page) => {
            write_nbt_str_field("action", "change_page", out);
            write_nbt_int_field("page", *page, out);
            out.push(mc_nbt::tag_id::END);
        }
        ClickEvent::CopyToClipboard(v) => {
            write_nbt_str_field("action", "copy_to_clipboard", out);
            write_nbt_str_field("value", v, out);
            out.push(mc_nbt::tag_id::END);
        }
        ClickEvent::Custom { id, payload } => {
            write_nbt_str_field("action", "custom", out);
            write_nbt_ascii_key(mc_nbt::tag_id::STRING, "id", out);
            write_nbt_identifier_value(id, out);
            if let Some(p) = payload {
                out.push(p.id());
                if p.id() != mc_nbt::tag_id::END {
                    out.extend_from_slice(&(7u16).to_be_bytes());
                    out.extend_from_slice(b"payload");
                    let _ = mc_nbt::binary::write_tag_payload(p, out);
                }
            }
            out.push(mc_nbt::tag_id::END);
        }
        ClickEvent::Raw(raw) => {
            let _ = mc_nbt::binary::write_tag_payload(&Tag::Compound(raw.clone()), out);
        }
    }
}

fn write_hover_event_payload(ev: &HoverEvent, out: &mut Vec<u8>) {
    match ev {
        HoverEvent::ShowText(text) => {
            write_nbt_str_field("action", "show_text", out);
            write_text_field("value", text, out);
            out.push(mc_nbt::tag_id::END);
        }
        HoverEvent::ShowItem(item) => {
            // If `item` contains `"action"`, fall back to `encode_hover_event` to preserve exact IndexMap overwrite.
            if item.contains_key("action") {
                let c = encode_hover_event(ev);
                let _ = mc_nbt::binary::write_tag_payload(&Tag::Compound(c), out);
            } else {
                write_nbt_str_field("action", "show_item", out);
                for (k, v) in item.iter() {
                    out.push(v.id());
                    if v.id() != mc_nbt::tag_id::END {
                        let _ = mc_nbt::mutf8::write_utf(out, k);
                        let _ = mc_nbt::binary::write_tag_payload(v, out);
                    }
                }
                out.push(mc_nbt::tag_id::END);
            }
        }
        HoverEvent::ShowEntity { entity_type, uuid, name } => {
            write_nbt_str_field("action", "show_entity", out);
            write_nbt_ascii_key(mc_nbt::tag_id::STRING, "id", out);
            write_nbt_identifier_value(entity_type, out);
            write_nbt_ascii_key(mc_nbt::tag_id::INT_ARRAY, "uuid", out);
            out.extend_from_slice(&4i32.to_be_bytes());
            let b = uuid.as_u128();
            out.extend_from_slice(&((b >> 96) as i32).to_be_bytes());
            out.extend_from_slice(&((b >> 64) as i32).to_be_bytes());
            out.extend_from_slice(&((b >> 32) as i32).to_be_bytes());
            out.extend_from_slice(&(b as i32).to_be_bytes());
            if let Some(n) = name {
                write_text_field("name", n, out);
            }
            out.push(mc_nbt::tag_id::END);
        }
        HoverEvent::Raw(raw) => {
            let _ = mc_nbt::binary::write_tag_payload(&Tag::Compound(raw.clone()), out);
        }
    }
}

/// Decode a `Style` NBT compound (the read side of
/// `Style.Serializer.TRUSTED_STREAM_CODEC`).
pub fn decode_style_nbt(r: &mut &[u8]) -> Result<Style, DecodeError> {
    match mc_nbt::read_network(r).map_err(|e| DecodeError::Nbt(format!("{e:?}")))? {
        Tag::Compound(c) => decode_style(&c),
        other => Err(DecodeError::BadNbtRoot { expected: "compound", found: format!("{other:?}") }),
    }
}

fn encode_contents(content: &TextContent, c: &mut Compound) {
    match content {
        TextContent::Text(s) => {
            c.insert(String::from("text"), Tag::String(s.clone()));
        }
        TextContent::Translatable { key, fallback, args } => {
            c.insert(String::from("translate"), Tag::String(key.clone()));
            if let Some(f) = fallback {
                c.insert(String::from("fallback"), Tag::String(f.clone()));
            }
            if !args.is_empty() {
                let list: Vec<Tag> = args
                    .iter()
                    .map(|a| match a {
                        TextArg::Primitive(t) => t.clone(),
                        TextArg::Component(t) => t.to_nbt(),
                    })
                    .collect();
                c.insert(String::from("with"), Tag::List(List::from_vec(list)));
            }
        }
        TextContent::Keybind(k) => {
            c.insert(String::from("keybind"), Tag::String(k.clone()));
        }
        TextContent::Score { name, objective, value } => {
            let mut sc = Compound::new();
            sc.insert(String::from("name"), Tag::String(name.clone()));
            sc.insert(String::from("objective"), Tag::String(objective.clone()));
            if let Some(v) = value {
                sc.insert(String::from("value"), Tag::String(v.clone()));
            }
            c.insert(String::from("score"), Tag::Compound(sc));
        }
        TextContent::Selector { selector, separator } => {
            c.insert(String::from("selector"), Tag::String(selector.clone()));
            if let Some(sep) = separator {
                c.insert(String::from("separator"), sep.to_nbt());
            }
        }
        TextContent::Nbt { path, interpret, separator, source } => {
            c.insert(String::from("nbt"), Tag::String(path.clone()));
            if *interpret {
                c.insert(String::from("interpret"), Tag::Byte(1));
            }
            if let Some(sep) = separator {
                c.insert(String::from("separator"), sep.to_nbt());
            }
            match source {
                NbtDataSource::Entity(sel) => {
                    c.insert(String::from("entity"), Tag::String(sel.clone()));
                }
                NbtDataSource::Block(x, y, z) => {
                    c.insert(String::from("block"), Tag::String(format!("{x} {y} {z}")));
                }
                NbtDataSource::Storage(id) => {
                    c.insert(String::from("storage"), Tag::String(id.to_string()));
                }
            }
        }
        // `ObjectContents` + `AtlasSprite`/`PlayerSprite` (`ObjectInfos`
        // names the two infos; `AtlasSprite` / `PlayerSprite`
        // are the flat record codecs): the info is spread into the TOP-LEVEL
        // compound, no nested `atlas`/`player` object.
        TextContent::ObjectSprite { atlas, sprite, fallback } => {
            if atlas != &default_atlas() {
                c.insert(String::from("atlas"), Tag::String(atlas.to_string()));
            }
            c.insert(String::from("sprite"), Tag::String(sprite.to_string()));
            if let Some(f) = fallback {
                c.insert(String::from("fallback"), f.to_nbt());
            }
        }
        TextContent::ObjectPlayer { player, hat, fallback } => {
            c.insert(String::from("player"), player.to_nbt());
            if !hat {
                c.insert(String::from("hat"), Tag::Byte(0));
            }
            if let Some(f) = fallback {
                c.insert(String::from("fallback"), f.to_nbt());
            }
        }
        TextContent::Raw(compound) => {
            for (k, v) in compound.iter() {
                c.insert(String::from(k), v.clone());
            }
        }
    }
}

fn encode_style(style: &Style, c: &mut Compound) {
    if let Some(color) = style.color {
        c.insert(String::from("color"), Tag::String(color.serialize()));
    }
    if let Some(argb) = style.shadow_color {
        c.insert(String::from("shadow_color"), Tag::Int(argb));
    }
    if let Some(v) = style.bold {
        c.insert(String::from("bold"), Tag::Byte(v as i8));
    }
    if let Some(v) = style.italic {
        c.insert(String::from("italic"), Tag::Byte(v as i8));
    }
    if let Some(v) = style.underlined {
        c.insert(String::from("underlined"), Tag::Byte(v as i8));
    }
    if let Some(v) = style.strikethrough {
        c.insert(String::from("strikethrough"), Tag::Byte(v as i8));
    }
    if let Some(v) = style.obfuscated {
        c.insert(String::from("obfuscated"), Tag::Byte(v as i8));
    }
    if let Some(ev) = &style.click_event {
        c.insert(String::from("click_event"), Tag::Compound(encode_click_event(ev)));
    }
    if let Some(ev) = &style.hover_event {
        c.insert(String::from("hover_event"), Tag::Compound(encode_hover_event(ev)));
    }
    if let Some(s) = &style.insertion {
        c.insert(String::from("insertion"), Tag::String(s.clone()));
    }
    if let Some(f) = &style.font {
        c.insert(String::from("font"), Tag::String(f.to_string()));
    }
}

fn encode_click_event(ev: &ClickEvent) -> Compound {
    let mut c = Compound::new();
    let put_str = |c: &mut Compound, key: &str, v: &str| c.insert(String::from(key), Tag::String(v.to_string()));
    match ev {
        ClickEvent::OpenUrl(url) => {
            put_str(&mut c, "action", "open_url");
            put_str(&mut c, "url", url);
        }
        ClickEvent::OpenFile(path) => {
            put_str(&mut c, "action", "open_file");
            put_str(&mut c, "path", path);
        }
        ClickEvent::RunCommand(cmd) => {
            put_str(&mut c, "action", "run_command");
            put_str(&mut c, "command", cmd);
        }
        ClickEvent::SuggestCommand(cmd) => {
            put_str(&mut c, "action", "suggest_command");
            put_str(&mut c, "command", cmd);
        }
        ClickEvent::ShowDialog(tag) => {
            put_str(&mut c, "action", "show_dialog");
            c.insert(String::from("dialog"), tag.clone());
        }
        ClickEvent::ChangePage(page) => {
            put_str(&mut c, "action", "change_page");
            c.insert(String::from("page"), Tag::Int(*page));
        }
        ClickEvent::CopyToClipboard(v) => {
            put_str(&mut c, "action", "copy_to_clipboard");
            put_str(&mut c, "value", v);
        }
        ClickEvent::Custom { id, payload } => {
            put_str(&mut c, "action", "custom");
            put_str(&mut c, "id", &id.to_string());
            if let Some(p) = payload {
                c.insert(String::from("payload"), p.clone());
            }
        }
        ClickEvent::Raw(raw) => {
            return raw.clone();
        }
    }
    c
}

fn encode_hover_event(ev: &HoverEvent) -> Compound {
    let mut c = Compound::new();
    match ev {
        HoverEvent::ShowText(text) => {
            c.insert(String::from("action"), Tag::String(String::from("show_text")));
            c.insert(String::from("value"), text.to_nbt());
        }
        HoverEvent::ShowItem(item) => {
            c.insert(String::from("action"), Tag::String("show_item".into()));
            for (k, v) in item.iter() {
                c.insert(String::from(k), v.clone());
            }
        }
        HoverEvent::ShowEntity { entity_type, uuid, name } => {
            c.insert(String::from("action"), Tag::String("show_entity".into()));
            c.insert(String::from("id"), Tag::String(entity_type.to_string()));
            c.insert(String::from("uuid"), uuid_to_nbt(*uuid));
            if let Some(n) = name {
                c.insert(String::from("name"), n.to_nbt());
            }
        }
        HoverEvent::Raw(raw) => {
            return raw.clone();
        }
    }
    c
}

/// UUID as the NBT int-array form (`UUIDUtil.LENIENT_CODEC`/`CODEC` accepts
/// `[I; 4]` and the string form).
pub fn uuid_to_nbt(uuid: Uuid) -> Tag {
    let b = uuid.as_u128();
    Tag::IntArray(vec![
        (b >> 96) as i32,
        (b >> 64) as i32,
        (b >> 32) as i32,
        b as i32,
    ])
}

/// Lenient UUID decode (`UUIDUtil.LENIENT_CODEC`): int array of 4, or string.
pub fn nbt_to_uuid(t: &Tag) -> Option<Uuid> {
    match t {
        Tag::IntArray(a) if a.len() == 4 => {
            let bits = ((a[0] as u32 as u128) << 96)
                | ((a[1] as u32 as u128) << 64)
                | ((a[2] as u32 as u128) << 32)
                | (a[3] as u32 as u128);
            Some(Uuid::from_u128(bits))
        }
        Tag::String(s) => Uuid::parse_str(s).ok(),
        _ => None,
    }
}

fn decode_compound(c: &Compound) -> Result<Text, DecodeError> {
    // Fuzzy decode: `StrictEither` — `type` wins when present, else detect
    // from content keys (ComponentSerialization.FuzzyCodec order).
    let content = match c.get("type").and_then(tag_str).as_deref() {
        Some("text") => TextContent::Text(str_field(c, "text")?),
        Some("translatable") => decode_translatable(c)?,
        Some("keybind") => TextContent::Keybind(str_field(c, "keybind")?),
        Some("score") => decode_score(c)?,
        Some("selector") => TextContent::Selector {
            selector: str_field(c, "selector")?,
            separator: opt_component_field(c, "separator")?,
        },
        Some("nbt") => decode_nbt(c)?,
        Some("object") => decode_object(c)?,
        Some(_) => raw_content(c),
        None if has(c, "text") => TextContent::Text(str_field(c, "text")?),
        None if has(c, "translate") => decode_translatable(c)?,
        None if has(c, "keybind") => TextContent::Keybind(str_field(c, "keybind")?),
        None if has(c, "score") => decode_score(c)?,
        None if has(c, "selector") => TextContent::Selector {
            selector: str_field(c, "selector")?,
            separator: opt_component_field(c, "separator")?,
        },
        None if has(c, "nbt") => decode_nbt(c)?,
        None if has(c, "sprite") || has(c, "player") || has(c, "atlas") => decode_object(c)?,
        None => raw_content(c),
    };
    let style = decode_style(c)?;
    let extra = match c.get("extra") {
        Some(Tag::List(l)) => l.iter().map(Text::from_nbt).collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
        Some(_) => return Err(DecodeError::Other("bad 'extra'".into())),
    };
    Ok(Text { content, style, extra })
}

/// Unknown/foreign content: whole compound minus style keys and `extra`,
/// preserved verbatim for round-trip encode.
fn raw_content(c: &Compound) -> TextContent {
    let mut raw = c.clone();
    for k in STYLE_KEYS {
        raw.remove(k);
    }
    raw.remove("extra");
    TextContent::Raw(raw)
}

fn decode_translatable(c: &Compound) -> Result<TextContent, DecodeError> {
    let key = str_field(c, "translate")?;
    let fallback = opt_str_field(c, "fallback")?;
    let args = match c.get("with") {
        Some(Tag::List(l)) => l
            .iter()
            .map(|t| match t {
                // ARG_CODEC = either(primitive, component). A primitive arg
                // may itself be an NBT string (a component that collapsed on
                // encode); only compounds/lists decode as components.
                Tag::Compound(_) | Tag::List(_) => Ok(TextArg::Component(Box::new(Text::from_nbt(t)?))),
                _ => Ok(TextArg::Primitive(t.clone())),
            })
            .collect::<Result<Vec<_>, DecodeError>>()?,
        Some(_) => return Err(DecodeError::Other("bad 'with' arg list".into())),
        None => Vec::new(),
    };
    Ok(TextContent::Translatable { key, fallback, args })
}

fn decode_score(c: &Compound) -> Result<TextContent, DecodeError> {
    let sc = match c.get("score") {
        Some(Tag::Compound(c)) => c,
        _ => return Err(DecodeError::Other("bad score contents".into())),
    };
    Ok(TextContent::Score {
        name: str_field(sc, "name")?,
        objective: str_field(sc, "objective")?,
        value: opt_str_field(sc, "value")?,
    })
}

fn decode_nbt(c: &Compound) -> Result<TextContent, DecodeError> {
    let source = if let Some(Tag::String(s)) = c.get("entity") {
        NbtDataSource::Entity(s.clone())
    } else if let Some(Tag::String(s)) = c.get("block") {
        let mut it = s.split_whitespace().filter_map(|p| p.parse::<i32>().ok());
        match (it.next(), it.next(), it.next()) {
            (Some(x), Some(y), Some(z)) => NbtDataSource::Block(x, y, z),
            _ => return Err(DecodeError::Other("bad nbt block source".into())),
        }
    } else if let Some(Tag::String(s)) = c.get("storage") {
        NbtDataSource::Storage(s.parse()?)
    } else {
        return Err(DecodeError::Other("nbt contents missing source".into()));
    };
    Ok(TextContent::Nbt {
        path: str_field(c, "nbt")?,
        interpret: c.get("interpret").and_then(tag_bool).unwrap_or(false),
        separator: opt_component_field(c, "separator")?,
        source,
    })
}

/// `AtlasSprite.DEFAULT_ATLAS` — `AtlasIds.BLOCKS` = `minecraft:blocks`
/// (`AtlasSprite`, `vanilla-reference:8`).
pub fn default_atlas() -> Identifier {
    Identifier::new("minecraft", "blocks")
}

fn decode_object(c: &Compound) -> Result<TextContent, DecodeError> {
    // `ObjectContents.MAP_CODEC` = `ObjectInfos.CODEC` (fuzzy over
    // `AtlasSprite`/`PlayerSprite`) + `fallback` (`ObjectContents`).
    let fallback = opt_component_field(c, "fallback")?;
    if has(c, "sprite") {
        // Flat `AtlasSprite`: `atlas` defaults to `minecraft:blocks`
        // (`AtlasSprite`).
        let atlas = match c.get("atlas") {
            Some(_) => str_field(c, "atlas")?.parse()?,
            None => default_atlas(),
        };
        return Ok(TextContent::ObjectSprite {
            atlas,
            sprite: str_field(c, "sprite")?.parse()?,
            fallback,
        });
    }
    if has(c, "player") {
        // Flat `PlayerSprite`: `hat` defaults to true
        // (`PlayerSprite`).
        let hat = c.get("hat").and_then(tag_bool).unwrap_or(true);
        let player = crate::item::ResolvableProfile::from_nbt_tag(
            c.get("player").expect("has(player)"),
        )?;
        return Ok(TextContent::ObjectPlayer { player: Box::new(player), hat, fallback });
    }
    // Neither info matches: keep the compound verbatim (an unknown third
    // `ObjectInfo` id) so a round-trip does not lose it.
    Ok(raw_content(c))
}

fn tag_str(t: &Tag) -> Option<String> {
    match t {
        Tag::String(s) => Some(s.clone()),
        _ => None,
    }
}
fn tag_bool(t: &Tag) -> Option<bool> {
    match t {
        Tag::Byte(b) => Some(*b != 0),
        _ => None,
    }
}

const STYLE_KEYS: &[&str] = &[
    "color", "shadow_color", "bold", "italic", "underlined", "strikethrough", "obfuscated",
    "click_event", "hover_event", "insertion", "font",
];

fn has(c: &Compound, key: &str) -> bool {
    c.get(key).is_some()
}
fn str_field(c: &Compound, key: &str) -> Result<String, DecodeError> {
    match c.get(key) {
        Some(Tag::String(s)) => Ok(s.clone()),
        Some(other) => Err(DecodeError::BadNbtRoot { expected: "string", found: format!("{other:?}") }),
        None => Err(DecodeError::Other(format!("missing field {key}"))),
    }
}
fn opt_str_field(c: &Compound, key: &str) -> Result<Option<String>, DecodeError> {
    match c.get(key) {
        Some(Tag::String(s)) => Ok(Some(s.clone())),
        None => Ok(None),
        Some(other) => Err(DecodeError::BadNbtRoot { expected: "string", found: format!("{other:?}") }),
    }
}
fn opt_component_field(c: &Compound, key: &str) -> Result<Option<Box<Text>>, DecodeError> {
    match c.get(key) {
        None => Ok(None),
        Some(t) => Ok(Some(Box::new(Text::from_nbt(t)?))),
    }
}
fn opt_bool_field(c: &Compound, key: &str) -> Option<bool> {
    c.get(key).and_then(tag_bool)
}

fn decode_style(c: &Compound) -> Result<Style, DecodeError> {
    // `ComponentSerialization.CODEC` decodes `color` through `TextColor.CODEC` → `parseColor`
    // (`TextColor`): an unknown name or a bad `#` value fails the whole decode with
    // the `DataResult` error string verbatim (`/tellraw` reports it as `argument.component.invalid`).
    let color = match c.get("color") {
        Some(Tag::String(s)) => {
            if let Some(hex) = s.strip_prefix('#') {
                match u32::from_str_radix(hex, 16) {
                    Ok(v) if v <= 0xffffff => Some(TextColor::Rgb(v)),
                    Ok(_) => {
                        return Err(DecodeError::Other(format!("Color value out of range: {s}")));
                    }
                    Err(_) => return Err(DecodeError::Other(format!("Invalid color value: {s}"))),
                }
            } else {
                match TextColor::parse(s) {
                    Some(c) => Some(c),
                    None => return Err(DecodeError::Other(format!("Invalid color name: {s}"))),
                }
            }
        }
        _ => None,
    };
    let shadow_color = match c.get("shadow_color") {
        Some(Tag::Int(v)) => Some(*v),
        _ => None,
    };
    let click_event = match c.get("click_event") {
        Some(Tag::Compound(ce)) => Some(decode_click_event(ce)?),
        _ => None,
    };
    let hover_event = match c.get("hover_event") {
        Some(Tag::Compound(he)) => Some(decode_hover_event(he)?),
        _ => None,
    };
    let font = match c.get("font") {
        Some(Tag::String(s)) => Some(s.parse()?),
        _ => None,
    };
    Ok(Style {
        color,
        shadow_color,
        bold: opt_bool_field(c, "bold"),
        italic: opt_bool_field(c, "italic"),
        underlined: opt_bool_field(c, "underlined"),
        strikethrough: opt_bool_field(c, "strikethrough"),
        obfuscated: opt_bool_field(c, "obfuscated"),
        click_event,
        hover_event,
        insertion: opt_str_field(c, "insertion")?,
        font,
    })
}

fn decode_click_event(c: &Compound) -> Result<ClickEvent, DecodeError> {
    let action = str_field(c, "action")?;
    Ok(match action.as_str() {
        "open_url" => ClickEvent::OpenUrl(str_field(c, "url")?),
        "open_file" => ClickEvent::OpenFile(str_field(c, "path")?),
        "run_command" => ClickEvent::RunCommand(str_field(c, "command")?),
        "suggest_command" => ClickEvent::SuggestCommand(str_field(c, "command")?),
        "show_dialog" => ClickEvent::ShowDialog(c.get("dialog").cloned().unwrap_or(Tag::Compound(Compound::new()))),
        "change_page" => ClickEvent::ChangePage(match c.get("page") {
            Some(Tag::Int(i)) => *i,
            Some(Tag::String(s)) => s.parse().unwrap_or(0),
            _ => 0,
        }),
        "copy_to_clipboard" => ClickEvent::CopyToClipboard(str_field(c, "value")?),
        "custom" => ClickEvent::Custom {
            id: str_field(c, "id")?.parse()?,
            payload: c.get("payload").cloned(),
        },
        _ => ClickEvent::Raw(c.clone()),
    })
}

fn decode_hover_event(c: &Compound) -> Result<HoverEvent, DecodeError> {
    let action = str_field(c, "action")?;
    Ok(match action.as_str() {
        "show_text" => match c.get("value") {
            Some(t) => HoverEvent::ShowText(Box::new(Text::from_nbt(t)?)),
            None => HoverEvent::Raw(c.clone()),
        },
        "show_item" => {
            let mut raw = c.clone();
            raw.remove("action");
            HoverEvent::ShowItem(raw)
        }
        "show_entity" => {
            let et = str_field(c, "id")?.parse()?;
            let uuid = c.get("uuid").and_then(hover_uuid).unwrap_or_default();
            HoverEvent::ShowEntity { entity_type: et, uuid, name: opt_component_field(c, "name")? }
        }
        _ => HoverEvent::Raw(c.clone()),
    })
}

/// `show_entity` can cross the WIT JSON bridge, where an NBT int array
/// becomes a generic list of four integer tags.
fn hover_uuid(tag: &Tag) -> Option<Uuid> {
    let Tag::List(parts) = tag else { return nbt_to_uuid(tag) };
    if parts.len() != 4 {
        return None;
    }
    let mut bits = 0u128;
    for part in parts.iter() {
        let part = match part {
            Tag::Byte(n) => i32::from(*n),
            Tag::Short(n) => i32::from(*n),
            Tag::Int(n) => *n,
            _ => return None,
        };
        bits = (bits << 32) | u128::from(part as u32);
    }
    Some(Uuid::from_u128(bits))
}

/// `lenientJson` codec for the status/login packets that carry a component as
/// a JSON string (`ClientboundLoginDisconnectPacket`, `ClientboundStatusResponsePacket`).
pub fn read_lenient_json(r: &mut &[u8], max_chars: usize) -> Result<String, DecodeError> {
    read_utf8(r, max_chars)
}
pub fn write_lenient_json(out: &mut Vec<u8>, json: &str, max_chars: usize) {
    write_utf8(out, json, max_chars);
}

/// `TranslatableContents.decomposeTemplate` (TranslatableContents)
/// over rendered arguments. `%s` takes the next argument, `%n$s` the n-th
/// (1-based), `%%` is a percent sign. Any other `%` form, or an argument past
/// the end, fails the whole template: vanilla then shows the template itself,
/// unformatted (`decompose` catches `TranslatableFormatException`,
/// TranslatableContents).
fn format_translation(template: &str, args: &[String]) -> String {
    format_checked(template, args).unwrap_or_else(|| template.to_string())
}

fn format_checked(template: &str, args: &[String]) -> Option<String> {
    let mut out = String::with_capacity(template.len());
    let mut next = 0usize;
    let mut rest = template;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        // `(\d+)\$` explicit position; without it the `%` must be followed directly.
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        let (position, tail) = if digits > 0 && after.as_bytes().get(digits) == Some(&b'$') {
            (Some(after[..digits].parse::<usize>().ok()?), &after[digits + 1..])
        } else {
            (None, after)
        };
        match tail.as_bytes().first() {
            Some(b'%') if position.is_none() => out.push('%'),
            Some(b's') => {
                let index = match position {
                    // `Integer.parseInt(group) - 1`; `%0$s` is out of range.
                    Some(n) => n.checked_sub(1)?,
                    None => {
                        next += 1;
                        next - 1
                    }
                };
                out.push_str(args.get(index)?);
            }
            _ => return None,
        }
        rest = &tail[1..];
    }
    out.push_str(rest);
    Some(out)
}

/// `TranslatableContents.getArgument` (TranslatableContents): a
/// component argument renders as its own plain text; an NBT primitive renders as
/// `Object.toString()` would.
fn arg_plain(arg: &TextArg) -> String {
    match arg {
        TextArg::Component(t) => t.to_plain(),
        TextArg::Primitive(tag) => primitive_plain(tag),
    }
}

fn primitive_plain(tag: &Tag) -> String {
    match tag {
        Tag::String(s) => s.clone(),
        Tag::Byte(v) => v.to_string(),
        Tag::Short(v) => v.to_string(),
        Tag::Int(v) => v.to_string(),
        Tag::Long(v) => v.to_string(),
        Tag::Float(v) => java_fp(v.is_nan(), v.is_infinite(), v.is_sign_negative(), v.to_string()),
        Tag::Double(v) => java_fp(v.is_nan(), v.is_infinite(), v.is_sign_negative(), v.to_string()),
        // Lists, compounds and arrays are not valid translation arguments.
        _ => String::new(),
    }
}

/// `Float.toString`/`Double.toString` for the common range: integral values
/// keep `.0`, NaN and infinities use Java's spellings. Java's scientific form
/// outside 1e-3..1e7 is not reproduced.
fn java_fp(nan: bool, infinite: bool, negative: bool, shortest: String) -> String {
    if nan {
        return "NaN".into();
    }
    if infinite {
        return if negative { "-Infinity".into() } else { "Infinity".into() };
    }
    if shortest.contains('.') { shortest } else { shortest + ".0" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_collapses_to_string() {
        assert_eq!(Text::literal("hi").to_nbt(), Tag::String("hi".into()));
    }

    #[test]
    fn nbt_strings_that_look_like_components_remain_literal() {
        for s in [r#"{"text":"SmpDrop"}"#, "{translate:'example'}", "{}"] {
            let tag = Tag::String(s.into());
            assert_eq!(Text::from_nbt(&tag).unwrap().to_nbt(), tag);
        }
    }

    #[test]
    fn styled_literal_is_compound() {
        let t = Text::literal("hi").named("red").bold();
        let Tag::Compound(c) = t.to_nbt() else { panic!() };
        assert_eq!(c.get("text"), Some(&Tag::String("hi".into())));
        assert_eq!(c.get("color"), Some(&Tag::String("red".into())));
        assert_eq!(c.get("bold"), Some(&Tag::Byte(1)));
        assert!(c.get("type").is_none());
    }

    #[test]
    fn roundtrip() {
        let t = Text::translatable_with("chat.type.text", vec![Text::literal("a"), Text::literal("b")]).named("gold");
        let nbt = t.to_nbt();
        let back = Text::from_nbt(&nbt).unwrap();
        assert_eq!(back.to_nbt(), nbt);
    }

    /// `object` with an `AtlasSprite`: the FLAT vanilla shape
    /// `{sprite: "minecraft:item/clock_00"}` with `atlas` omitted when it is the
    /// default `minecraft:blocks` (`AtlasSprite`: `atlas` is
    /// `optionalFieldOf("atlas", AtlasIds.BLOCKS)` and the DFU `optionalFieldOf`
    /// drops a default value on encode). It must survive both encode and decode,
    /// because the client decodes it through `ObjectInfos.CODEC` — the old
    /// nested `{atlas: {sprite}}` form matched no info and fell back to literal
    /// text.
    #[test]
    fn atlas_sprite_object_uses_the_flat_vanilla_shape() {
        let sprite = Text {
            content: TextContent::ObjectSprite {
                atlas: default_atlas(),
                sprite: Identifier::new("minecraft", "item/clock_00"),
                fallback: None,
            },
            ..Default::default()
        };
        let Tag::Compound(c) = sprite.to_nbt() else { panic!("object is a compound") };
        assert!(c.get("atlas").is_none(), "default atlas is omitted");
        assert_eq!(c.get("sprite"), Some(&Tag::String("minecraft:item/clock_00".into())));
        assert!(c.get("type").is_none(), "fuzzy codec form, no type key");
        assert_eq!(Text::from_nbt(&sprite.to_nbt()).unwrap(), sprite);

        // A non-default atlas is written explicitly (`<sprite:items:…>`).
        let items = Text {
            content: TextContent::ObjectSprite {
                atlas: Identifier::new("minecraft", "items"),
                sprite: Identifier::new("minecraft", "item/diamond_sword"),
                fallback: None,
            },
            ..Default::default()
        };
        let Tag::Compound(c) = items.to_nbt() else { panic!("object is a compound") };
        assert_eq!(c.get("atlas"), Some(&Tag::String("minecraft:items".into())));
        assert_eq!(Text::from_nbt(&items.to_nbt()).unwrap(), items);
    }

    /// `object` with a `PlayerSprite`: flat `{player: <ResolvableProfile>}`,
    /// `hat` written only when false (`PlayerSprite`:
    /// `Codec.BOOL.optionalFieldOf("hat", true)`).
    #[test]
    fn player_sprite_object_uses_the_flat_vanilla_shape() {
        let head = Text {
            content: TextContent::ObjectPlayer {
                player: Box::new(crate::item::ResolvableProfile::named("steve")),
                hat: true,
                fallback: None,
            },
            ..Default::default()
        };
        let Tag::Compound(c) = head.to_nbt() else { panic!("object is a compound") };
        assert!(c.get("hat").is_none(), "hat defaults to true");
        let Some(Tag::Compound(p)) = c.get("player") else { panic!("flat player profile") };
        assert_eq!(p.get("name"), Some(&Tag::String("steve".into())));
        assert_eq!(Text::from_nbt(&head.to_nbt()).unwrap(), head);

        let without_hat = Text {
            content: TextContent::ObjectPlayer {
                player: Box::new(crate::item::ResolvableProfile::named("steve")),
                hat: false,
                fallback: None,
            },
            ..Default::default()
        };
        let Tag::Compound(c) = without_hat.to_nbt() else { panic!("object is a compound") };
        assert_eq!(c.get("hat"), Some(&Tag::Byte(0)));
        assert_eq!(Text::from_nbt(&without_hat.to_nbt()).unwrap(), without_hat);
    }
}

#[cfg(test)]
mod plain_tests {
    use super::*;

    fn lit(s: &str) -> Text {
        Text::literal(s)
    }

    /// `commands.give.success.single` with its item rendered through
    /// `chat.square_brackets`, as `item_display_name` builds it.
    #[test]
    fn give_reply_renders_like_vanilla() {
        let item = Text::translatable_with("chat.square_brackets", vec![Text::translatable("item.minecraft.diamond_sword")]);
        let t = Text::translatable_with("commands.give.success.single", vec![lit("1"), item, lit("WDiffGV")]);
        assert_eq!(t.to_plain(), "Gave 1 [Diamond Sword] to WDiffGV");
    }

    #[test]
    fn literals_and_siblings_concatenate_without_style() {
        let t = lit("a").color(TextColor::named("red").unwrap()).then(lit("b"));
        assert_eq!(t.to_plain(), "ab");
    }

    #[test]
    fn missing_key_shows_the_key_or_the_fallback() {
        assert_eq!(Text::translatable("no.such.key").to_plain(), "no.such.key");
        assert_eq!(Text::translatable("no.such.key").fallback("Fallback").to_plain(), "Fallback");
    }

    /// Too few arguments: vanilla shows the template unformatted.
    #[test]
    fn short_argument_list_shows_the_raw_template() {
        let t = Text::translatable_with("commands.give.success.single", vec![lit("1")]);
        assert_eq!(t.to_plain(), "Gave %s %s to %s");
    }

    #[test]
    fn percent_escape_and_positional_arguments() {
        let pct = Text::translatable_with("no.such", vec![lit("x")]).fallback("100%% %s");
        assert_eq!(pct.to_plain(), "100% x");
        let pos = Text::translatable_with("no.such", vec![lit("a"), lit("b")]).fallback("%2$s then %1$s");
        assert_eq!(pos.to_plain(), "b then a");
    }

    #[test]
    fn unsupported_or_stray_percent_shows_the_template() {
        for tpl in ["%d items", "50% done", "%0$s", "%1s", "end %"] {
            let t = Text::translatable_with("no.such", vec![lit("x")]).fallback(tpl);
            assert_eq!(t.to_plain(), tpl, "template {tpl:?}");
        }
    }

    #[test]
    fn primitive_arguments_stringify_like_java() {
        let t = Text::translatable("no.such").fallback("%s %s %s %s").arg(TextArg::Primitive(Tag::Int(-3)));
        let t = t.arg(TextArg::Primitive(Tag::Double(2.0)));
        let t = t.arg(TextArg::Primitive(Tag::String("hi".into())));
        let t = t.arg(TextArg::Primitive(Tag::Long(7)));
        assert_eq!(t.to_plain(), "-3 2.0 hi 7");
    }
}

#[cfg(test)]
mod nesting_tests {
    use super::*;

    fn nested(levels: usize) -> Tag {
        let mut tag = Tag::String("leaf".into());
        for _ in 0..levels {
            let mut c = Compound::new();
            c.insert(String::from("text"), Tag::String("x".into()));
            c.insert(String::from("extra"), Tag::List(List::from_vec(vec![tag])));
            tag = Tag::Compound(c);
        }
        tag
    }

    #[test]
    fn text_nesting_is_bounded_on_a_server_stack() {
        mc_nbt::run_on_decode_stack(|| {
            // `n` nested compounds plus the leaf string make `n + 1` `from_nbt`
            // frames; the cap admits exactly MAX_TEXT_NEST of them.
            let levels = MAX_TEXT_NEST as usize;
            assert!(Text::from_nbt(&nested(levels - 1)).is_ok());
            assert!(Text::from_nbt(&nested(levels)).is_err());
        });
    }

    /// `1 << 32` in each UUID word must stay unsigned (`nbt_to_uuid` agrees).
    #[test]
    fn hover_entity_uuid_keeps_negative_words_unsigned() {
        let mut c = Compound::new();
        c.insert(String::from("action"), Tag::String("show_entity".into()));
        c.insert(String::from("id"), Tag::String("minecraft:pig".into()));
        c.insert(String::from("uuid"), Tag::IntArray(vec![-1, -2, -3, -4]));
        let HoverEvent::ShowEntity { uuid, .. } = decode_hover_event(&c).unwrap() else {
            panic!("show_entity")
        };
        assert_eq!(uuid, Uuid::from_u128(0xFFFF_FFFF_FFFF_FFFE_FFFF_FFFD_FFFF_FFFC));
        assert_eq!(Some(uuid), nbt_to_uuid(&Tag::IntArray(vec![-1, -2, -3, -4])));
    }

    #[test]
    fn write_network_direct_is_byte_exact_with_to_nbt_across_variants() {
        let mut raw_item = Compound::new();
        raw_item.insert("id", Tag::String("minecraft:diamond_sword".into()));
        raw_item.insert("count", Tag::Int(1));

        let mut custom_raw = Compound::new();
        custom_raw.insert("custom_key", Tag::Int(42));

        let cases: Vec<Text> = vec![
            Text::literal("plain ascii"),
            Text::literal("unicode 🌍 \u{0000} §ahello"),
            Text::literal("styled")
                .named("gold")
                .bold()
                .italic()
                .underlined()
                .strikethrough()
                .obfuscated()
                .insertion("ins"),
            Text {
                content: TextContent::Text("rgb + shadow + font".into()),
                style: Style {
                    color: Some(TextColor::rgb(0x12AB34)),
                    shadow_color: Some(-0x00112233),
                    font: Some(Identifier::new("minecraft", "alt")),
                    click_event: Some(ClickEvent::RunCommand("/say hi".into())),
                    hover_event: Some(HoverEvent::ShowText(Box::new(
                        Text::literal("tip").named("aqua"),
                    ))),
                    ..Default::default()
                },
                extra: vec![
                    Text::literal("plain child"),
                    Text::literal("colored child").named("red").not_italic(),
                    Text::literal("another plain"),
                ],
            },
            // Homogeneous string extra list
            Text::literal("root")
                .named("green")
                .then(Text::literal("a"))
                .then(Text::literal("b")),
            // Homogeneous compound extra list
            Text::literal("root")
                .then(Text::literal("a").bold())
                .then(Text::literal("b").named("blue")),
            // Translatable with mixed args (primitives + plain & styled components)
            Text::translatable("chat.type.text")
                .fallback("<%s> %s")
                .arg(TextArg::Component(Box::new(Text::literal("Alice"))))
                .arg(TextArg::Component(Box::new(Text::literal("hi").named("yellow"))))
                .arg(TextArg::Primitive(Tag::Int(7)))
                .arg(TextArg::Primitive(Tag::String("raw".into()))),
            // Keybind, Score, Selector, Nbt, ObjectSprite, HoverEntity, HoverItem, ClickEvents, Raw
            Text { content: TextContent::Keybind("key.jump".into()), ..Default::default() },
            Text {
                content: TextContent::Score {
                    name: "Alice".into(),
                    objective: "kills".into(),
                    value: Some("9".into()),
                },
                ..Default::default()
            },
            Text {
                content: TextContent::Selector {
                    selector: "@a".into(),
                    separator: Some(Box::new(Text::literal(", ").named("gray"))),
                },
                ..Default::default()
            },
            Text {
                content: TextContent::Nbt {
                    path: "Pos".into(),
                    interpret: true,
                    separator: Some(Box::new(Text::literal(" | "))),
                    source: NbtDataSource::Block(1, 64, -3),
                },
                ..Default::default()
            },
            Text {
                content: TextContent::ObjectSprite {
                    atlas: Identifier::new("minecraft", "items"),
                    sprite: Identifier::new("minecraft", "item/clock_00"),
                    fallback: Some(Box::new(Text::literal("clock"))),
                },
                ..Default::default()
            },
            Text::literal("entity hover").hover(HoverEvent::ShowEntity {
                entity_type: Identifier::vanilla("zombie"),
                uuid: Uuid::from_u128(0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210),
                name: Some(Box::new(Text::literal("Bob").bold())),
            }),
            Text::literal("item hover")
                .click(ClickEvent::Custom {
                    id: Identifier::new("beichen", "btn"),
                    payload: Some(Tag::Int(123)),
                })
                .hover(HoverEvent::ShowItem(raw_item)),
            Text { content: TextContent::Raw(custom_raw), ..Default::default() },
        ];

        for (idx, t) in cases.iter().enumerate() {
            let mut expected = Vec::new();
            let tag = t.to_nbt();
            mc_nbt::write_network(&tag, &mut expected).unwrap();

            let mut actual = Vec::new();
            t.write_network_direct(&mut actual);

            assert_eq!(actual, expected, "case {idx} diverged from to_nbt(): {t:?}");
            let mut slice: &[u8] = &actual;
            let roundtrip = Text::decode_wire(&mut slice).unwrap();
            assert!(slice.is_empty());
            assert_eq!(roundtrip.to_nbt(), tag, "case {idx} decode mismatch");
        }

        // Also check standalone `encode_style_nbt`
        let style = Style {
            color: Some(TextColor::rgb(0xFF00AA)),
            shadow_color: Some(0x11223344),
            bold: Some(true),
            italic: Some(false),
            font: Some(Identifier::vanilla("uniform")),
            ..Default::default()
        };
        let mut expected_style = Vec::new();
        let mut sc = Compound::new();
        encode_style(&style, &mut sc);
        mc_nbt::write_network(&Tag::Compound(sc), &mut expected_style).unwrap();
        let mut actual_style = Vec::new();
        encode_style_nbt(&style, &mut actual_style);
        assert_eq!(actual_style, expected_style);
    }
}
