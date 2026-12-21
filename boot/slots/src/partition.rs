/// A NAND partition.  Offsets and sizes are bytes in the whole flash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Partition {
    pub name: &'static str,
    pub offset: u32,
    pub size: u32,
}
