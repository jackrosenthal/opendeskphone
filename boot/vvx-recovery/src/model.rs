//! What differs between the models.

use odp_smol_bcmring::gpio::Pin;
use odp_vvx_boot::layout::{self, Layout};
use odp_vvx_boot::stock;

pub struct Model {
    /// As in a firmware package.
    pub name: &'static str,
    /// The package, and a stock firmware file.
    pub files: [&'static str; 2],
    pub layout: &'static Layout,
    pub stock: &'static stock::Layout,
    pub gigabit: bool,
    pub panel: Panel,
    /// The message waiting LED.
    pub led: Pin,
}

// Each model has some of them.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    /// The Sitronix ST7567 of the VVX 101, 150, and 201.
    St7567,
    /// The UltraChip UC1698 of the VVX 300 and 310, on GPIOs.
    Uc1698Gpio,
    /// The same of the VVX 301 and 311, on the parallel interface.
    Uc1698Pif,
    /// The Data Image FX03056.
    Fx03056(Board),
    /// The Wintek WM-F3224VT of the VVX 500.
    WmF3224vt,
    /// The Data Image FG040370 of the VVX 600.
    Fg040370,
    /// The Ampire AM-480272 of the VVX 450.
    Am480272,
    /// The Ampire AM-240320 of the VVX 250, which stands on its side.
    Am240320,
}

/// The boards that carry the FX03056.
// Each model has some of them.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Board {
    /// Of the VVX 400 and 410.
    Vvx400,
    /// Of the VVX 401 and 411.
    Vvx401,
    Vvx350,
    /// Of some VVX 500 phones.
    Vvx500,
}

macro_rules! models {
    ($($feature:literal $name:literal $layout:ident $stock:ident $gigabit:literal $led:literal $panel:expr;)*) => {
        $(
            #[cfg(feature = $feature)]
            pub const MODEL: Model = Model {
                name: $name,
                files: [concat!($name, ".zip"), concat!($name, ".ld")],
                layout: &layout::$layout,
                stock: &stock::$stock,
                gigabit: $gigabit,
                panel: $panel,
                led: Pin::new($led),
            };
        )*
        #[cfg(not(any($(feature = $feature),*)))]
        compile_error!("build vvx-recovery with the feature of one VVX model, such as vvx400");
    };
}

models! {
    "vvx101" "VVX101" NAND_128M VVX101 false 0 Panel::St7567;
    "vvx150" "VVX150" NAND_128M VVX201 false 0 Panel::St7567;
    "vvx201" "VVX201" NAND_128M VVX201 false 0 Panel::St7567;
    "vvx250" "VVX250" NAND_256M VVX400 true 0 Panel::Am240320;
    "vvx300" "VVX300" NAND_256M VVX400 false 0 Panel::Uc1698Gpio;
    "vvx301" "VVX301" NAND_256M VVX400 false 0 Panel::Uc1698Pif;
    "vvx310" "VVX310" NAND_256M VVX400 true 0 Panel::Uc1698Gpio;
    "vvx311" "VVX311" NAND_256M VVX400 true 0 Panel::Uc1698Pif;
    "vvx350" "VVX350" NAND_256M VVX400 true 0 Panel::Fx03056(Board::Vvx350);
    "vvx400" "VVX400" NAND_256M VVX400 false 0 Panel::Fx03056(Board::Vvx400);
    "vvx401" "VVX401" NAND_256M VVX400 false 0 Panel::Fx03056(Board::Vvx401);
    "vvx410" "VVX410" NAND_256M VVX400 true 0 Panel::Fx03056(Board::Vvx400);
    "vvx411" "VVX411" NAND_256M VVX400 true 0 Panel::Fx03056(Board::Vvx401);
    "vvx450" "VVX450" NAND_256M VVX400 true 0 Panel::Am480272;
    "vvx500" "VVX500" NAND_256M VVX400 true 16 Panel::WmF3224vt;
    "vvx600" "VVX600" NAND_256M VVX400 true 16 Panel::Fg040370;
}
