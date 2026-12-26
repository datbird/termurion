//! The bounded reader of a resource tree. Both ends take one from a process they do not trust, so
//! every cap is checked as the JSON is read: nothing past a cap is built.

use std::fmt;

use serde::de::{DeserializeSeed, Error, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::msg::{
    DecodeError, FrameResourcesWire, MAX_RESOURCE_FRAMES, MAX_RESOURCES_PER_FRAME,
    MAX_TREE_RESOURCES, MAX_TREE_STRING_BYTES, MAX_URL,
};

const MAX_MIME: usize = 256;

#[derive(Default)]
struct Budget {
    entries: usize,
    string_bytes: usize,
    /// The cap that was passed.
    over: Option<&'static str>,
}

impl Budget {
    fn over<E: Error>(&mut self, what: &'static str) -> E {
        self.over = Some(what);
        E::custom(what)
    }
}

struct Text<'a> {
    budget: &'a mut Budget,
    max: usize,
    field: &'static str,
}

impl<'de> DeserializeSeed<'de> for Text<'_> {
    type Value = String;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<String, D::Error> {
        d.deserialize_str(self)
    }
}

impl Visitor<'_> for Text<'_> {
    type Value = String;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string")
    }
    fn visit_str<E: Error>(self, v: &str) -> Result<String, E> {
        if v.len() > self.max {
            return Err(self.budget.over(self.field));
        }
        self.budget.string_bytes += v.len();
        if self.budget.string_bytes > MAX_TREE_STRING_BYTES {
            return Err(self.budget.over("tree_strings"));
        }
        Ok(v.to_owned())
    }
}

/// One `[url, mime]` pair.
struct Entry<'a> {
    budget: &'a mut Budget,
    in_frame: usize,
}

impl<'de> DeserializeSeed<'de> for Entry<'_> {
    type Value = (String, String);
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        if self.in_frame >= MAX_RESOURCES_PER_FRAME {
            return Err(self.budget.over("frame_resources"));
        }
        if self.budget.entries >= MAX_TREE_RESOURCES {
            return Err(self.budget.over("tree_resources"));
        }
        self.budget.entries += 1;
        d.deserialize_tuple(2, self)
    }
}

impl<'de> Visitor<'de> for Entry<'_> {
    type Value = (String, String);
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a url and a mime type")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let budget = self.budget;
        let url = seq
            .next_element_seed(Text {
                budget: &mut *budget,
                max: MAX_URL,
                field: "resource_url",
            })?
            .ok_or_else(|| A::Error::custom("no url"))?;
        let mime = seq
            .next_element_seed(Text {
                budget,
                max: MAX_MIME,
                field: "resource_mime",
            })?
            .ok_or_else(|| A::Error::custom("no mime"))?;
        Ok((url, mime))
    }
}

struct Entries<'a>(&'a mut Budget);

impl<'de> DeserializeSeed<'de> for Entries<'_> {
    type Value = Vec<(String, String)>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Entries<'_> {
    type Value = Vec<(String, String)>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a list of resources")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut out = Vec::new();
        while let Some(entry) = seq.next_element_seed(Entry {
            budget: &mut *self.0,
            in_frame: out.len(),
        })? {
            out.push(entry);
        }
        Ok(out)
    }
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum FrameField {
    Frame,
    Url,
    Resources,
}

struct Frame<'a> {
    budget: &'a mut Budget,
    before: usize,
}

impl<'de> DeserializeSeed<'de> for Frame<'_> {
    type Value = FrameResourcesWire;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        if self.before >= MAX_RESOURCE_FRAMES {
            return Err(self.budget.over("resource_frames"));
        }
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Frame<'_> {
    type Value = FrameResourcesWire;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a frame")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let budget = self.budget;
        let (mut frame, mut url, mut resources) = (None::<Option<u64>>, None, None);
        while let Some(field) = map.next_key::<FrameField>()? {
            match field {
                FrameField::Frame if frame.is_none() => frame = Some(map.next_value()?),
                FrameField::Url if url.is_none() => {
                    url = Some(map.next_value_seed(Text {
                        budget: &mut *budget,
                        max: MAX_URL,
                        field: "frame_url",
                    })?);
                }
                FrameField::Resources if resources.is_none() => {
                    resources = Some(map.next_value_seed(Entries(&mut *budget))?);
                }
                _ => return Err(A::Error::custom("a field twice")),
            }
        }
        Ok(FrameResourcesWire {
            frame: frame.flatten(),
            url: url.ok_or_else(|| A::Error::missing_field("url"))?,
            resources: resources.ok_or_else(|| A::Error::missing_field("resources"))?,
        })
    }
}

struct Frames<'a>(&'a mut Budget);

impl<'de> DeserializeSeed<'de> for Frames<'_> {
    type Value = Vec<FrameResourcesWire>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Frames<'_> {
    type Value = Vec<FrameResourcesWire>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a list of frames")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut out = Vec::new();
        while let Some(frame) = seq.next_element_seed(Frame {
            budget: &mut *self.0,
            before: out.len(),
        })? {
            out.push(frame);
        }
        Ok(out)
    }
}

/// The web extension's `{"op":"resources_ok","frames":[..]}`.
struct Reply<'a>(&'a mut Budget);

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum ReplyField {
    Op,
    Frames,
}

impl<'de> Visitor<'de> for Reply<'_> {
    type Value = Vec<FrameResourcesWire>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a resource reply")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let budget = self.0;
        let (mut op, mut frames) = (false, None);
        while let Some(field) = map.next_key::<ReplyField>()? {
            match field {
                ReplyField::Op if !op => {
                    // Read without being kept: any other reply is not this one.
                    if !map.next_value_seed(IsResourcesOk)? {
                        return Err(A::Error::custom("not a resource reply"));
                    }
                    op = true;
                }
                ReplyField::Frames if frames.is_none() => {
                    frames = Some(map.next_value_seed(Frames(&mut *budget))?);
                }
                _ => return Err(A::Error::custom("a field twice")),
            }
        }
        match frames {
            Some(frames) if op => Ok(frames),
            _ => Err(A::Error::custom("not a resource reply")),
        }
    }
}

struct IsResourcesOk;

impl<'de> DeserializeSeed<'de> for IsResourcesOk {
    type Value = bool;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
        d.deserialize_str(self)
    }
}

impl Visitor<'_> for IsResourcesOk {
    type Value = bool;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a reply name")
    }
    fn visit_str<E: Error>(self, v: &str) -> Result<bool, E> {
        Ok(v == "resources_ok")
    }
}

fn read<'de, T>(
    bytes: &'de [u8],
    parse: impl FnOnce(
        &mut serde_json::Deserializer<serde_json::de::SliceRead<'de>>,
        &mut Budget,
    ) -> serde_json::Result<T>,
) -> Result<T, DecodeError> {
    let mut budget = Budget::default();
    let mut d = serde_json::Deserializer::from_slice(bytes);
    let out = parse(&mut d, &mut budget).and_then(|out| d.end().map(|()| out));
    out.map_err(|_| budget.over.map_or(DecodeError::Json, DecodeError::Bound))
}

/// The tree of a blob: a JSON list of frames.
pub fn decode_resource_tree(bytes: &[u8]) -> Result<Vec<FrameResourcesWire>, DecodeError> {
    read(bytes, |d, budget| Frames(budget).deserialize(d))
}

/// The tree of the web extension's reply.
pub fn decode_ext_resource_tree(bytes: &[u8]) -> Result<Vec<FrameResourcesWire>, DecodeError> {
    read(bytes, |d, budget| d.deserialize_map(Reply(budget)))
}
