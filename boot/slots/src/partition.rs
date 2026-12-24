/// A NAND partition.  Offsets and sizes are bytes in the whole flash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Partition {
    pub name: &'static str,
    pub offset: u32,
    pub size: u32,
}

impl Partition {
    /// The upper half, where the second copy of the recovery program is.
    pub const fn second_half(self) -> Partition {
        Partition {
            offset: self.offset + self.size / 2,
            size: self.size / 2,
            ..self
        }
    }
}
