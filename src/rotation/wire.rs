//! Reading protobuf messages without their schema.
//!
//! The commands the recorder needs are not in `auto-artifactarium`'s protos, and their field
//! numbers change with every game version. The wire format alone says where each field starts
//! and ends, which is enough when the numbers come from a profile (see `profile`).

/// One field of a message, borrowed from the message's bytes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value<'a> {
    Varint(u64),
    Fixed32([u8; 4]),
    Fixed64([u8; 8]),
    Bytes(&'a [u8]),
}

/// The fields of one message, in the order they were written.
#[derive(Clone, Debug, Default)]
pub struct Message<'a> {
    fields: Vec<(u32, Value<'a>)>,
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *buf.get(*pos)?;
        *pos += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

impl<'a> Message<'a> {
    /// Splits a serialized message into its fields. `None` if the bytes are not a complete,
    /// well-formed message.
    pub fn parse(buf: &'a [u8]) -> Option<Self> {
        let mut fields = Vec::new();
        let mut pos = 0;
        while pos < buf.len() {
            let key = read_varint(buf, &mut pos)?;
            let number = u32::try_from(key >> 3).ok().filter(|number| *number != 0)?;
            let value = match key & 7 {
                0 => Value::Varint(read_varint(buf, &mut pos)?),
                1 => {
                    let bytes = buf.get(pos..pos + 8)?;
                    pos += 8;
                    Value::Fixed64(bytes.try_into().ok()?)
                }
                2 => {
                    let len = usize::try_from(read_varint(buf, &mut pos)?).ok()?;
                    let bytes = buf.get(pos..pos.checked_add(len)?)?;
                    pos += len;
                    Value::Bytes(bytes)
                }
                5 => {
                    let bytes = buf.get(pos..pos + 4)?;
                    pos += 4;
                    Value::Fixed32(bytes.try_into().ok()?)
                }
                // Groups are not used by the game: seeing one means this is not a message.
                _ => return None,
            };
            fields.push((number, value));
        }
        Some(Self { fields })
    }

    fn first(&self, number: u32) -> Option<Value<'a>> {
        self.fields
            .iter()
            .find(|(field, _)| *field == number)
            .map(|(_, value)| *value)
    }

    pub fn varint(&self, number: u32) -> Option<u64> {
        match self.first(number)? {
            Value::Varint(value) => Some(value),
            _ => None,
        }
    }

    /// A varint field as an entity id, a hash or another 32 bit number.
    pub fn uint32(&self, number: u32) -> Option<u32> {
        u32::try_from(self.varint(number)?).ok()
    }

    pub fn float(&self, number: u32) -> Option<f32> {
        match self.first(number)? {
            Value::Fixed32(bytes) => Some(f32::from_le_bytes(bytes)),
            _ => None,
        }
    }

    pub fn fixed32(&self, number: u32) -> Option<u32> {
        match self.first(number)? {
            Value::Fixed32(bytes) => Some(u32::from_le_bytes(bytes)),
            _ => None,
        }
    }

    pub fn bytes(&self, number: u32) -> Option<&'a [u8]> {
        match self.first(number)? {
            Value::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    /// A field holding another message: a sub-message, or a `bytes` field carrying one.
    pub fn message(&self, number: u32) -> Option<Message<'a>> {
        Message::parse(self.bytes(number)?)
    }

    /// Every occurrence of a repeated message field.
    pub fn messages(&self, number: u32) -> impl Iterator<Item = Message<'a>> + '_ {
        self.fields
            .iter()
            .filter_map(move |(field, value)| match value {
                Value::Bytes(bytes) if *field == number => Message::parse(bytes),
                _ => None,
            })
    }

    /// A packed repeated integer field.
    pub fn packed_varints(&self, number: u32) -> Vec<u64> {
        let Some(bytes) = self.bytes(number) else {
            return Vec::new();
        };
        let mut values = Vec::new();
        let mut pos = 0;
        while pos < bytes.len() {
            match read_varint(bytes, &mut pos) {
                Some(value) => values.push(value),
                None => return Vec::new(),
            }
        }
        values
    }

    /// A repeated integer field, accepting both packed and unpacked encodings.
    pub fn repeated_varints(&self, number: u32) -> Vec<u64> {
        let mut values = Vec::new();
        for &(field, value) in &self.fields {
            if field != number {
                continue;
            }
            match value {
                Value::Varint(v) => values.push(v),
                Value::Bytes(bytes) => {
                    let mut pos = 0;
                    let mut packed = Vec::new();
                    let mut ok = true;
                    while pos < bytes.len() {
                        match read_varint(bytes, &mut pos) {
                            Some(v) => packed.push(v),
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok {
                        values.extend(packed);
                    }
                }
                _ => {}
            }
        }
        values
    }
}

/// Writing messages, for tests that need hand-made commands.
#[cfg(test)]
pub mod build {
    pub fn varint_bytes(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    }

    pub fn varint(number: u32, value: u64) -> Vec<u8> {
        [varint_bytes(u64::from(number) << 3), varint_bytes(value)].concat()
    }

    pub fn bytes(number: u32, value: &[u8]) -> Vec<u8> {
        [
            varint_bytes(u64::from(number) << 3 | 2),
            varint_bytes(value.len() as u64),
            value.to_vec(),
        ]
        .concat()
    }

    pub fn float(number: u32, value: f32) -> Vec<u8> {
        [
            varint_bytes(u64::from(number) << 3 | 5),
            value.to_le_bytes().to_vec(),
        ]
        .concat()
    }

    pub fn fixed32(number: u32, value: u32) -> Vec<u8> {
        [
            varint_bytes(u64::from(number) << 3 | 5),
            value.to_le_bytes().to_vec(),
        ]
        .concat()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_wire_type() {
        let inner = [build::varint(1, 7), build::float(2, 1.5)].concat();
        let buf = [
            build::varint(3, 300),
            build::float(6, 12345.5),
            build::fixed32(7, 0x1234_5678),
            build::bytes(14, &inner),
            build::bytes(14, &build::varint(1, 8)),
            build::bytes(
                636,
                &[build::varint_bytes(0x0800_0004), build::varint_bytes(2)].concat(),
            ),
        ]
        .concat();

        let message = Message::parse(&buf).unwrap();
        assert_eq!(message.varint(3), Some(300));
        assert_eq!(message.float(6), Some(12345.5));
        assert_eq!(message.fixed32(7), Some(0x1234_5678));
        assert_eq!(message.message(14).unwrap().varint(1), Some(7));
        assert_eq!(message.message(14).unwrap().float(2), Some(1.5));
        let repeated: Vec<_> = message.messages(14).map(|item| item.varint(1)).collect();
        assert_eq!(repeated, [Some(7), Some(8)]);
        assert_eq!(message.packed_varints(636), [0x0800_0004, 2]);

        // A field that is absent, or of another type than asked for.
        assert_eq!(message.varint(99), None);
        assert_eq!(message.float(3), None);
        assert_eq!(message.packed_varints(99), Vec::<u64>::new());
    }

    #[test]
    fn rejects_what_is_not_a_message() {
        // Truncated varint, truncated length-delimited field, field number 0, a group.
        assert!(Message::parse(&[0x08, 0x80]).is_none());
        assert!(Message::parse(&[0x12, 0x05, 0x01]).is_none());
        assert!(Message::parse(&[0x00, 0x01]).is_none());
        assert!(Message::parse(&[0x0b]).is_none());
        // Nothing at all is an empty message.
        assert!(Message::parse(&[]).unwrap().fields.is_empty());
    }
}
