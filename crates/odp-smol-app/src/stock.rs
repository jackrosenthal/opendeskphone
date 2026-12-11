//! Installing stock firmware, in the order and with the power-cut windows
//! that `opendeskphone_ht5xx_image`'s documentation gives.

use alloc::format;
use alloc::string::String;

use embedded_storage_async::nor_flash::NorFlash;
use opendeskphone_ht5xx_image::stock::{BASE, BOOT, CORE, EXTRA, PARTITIONS, PROG, Stock};

use crate::base::{Base, Core};
use crate::golden::{self, Outcome};

const ATTEMPTS: usize = 3;

pub async fn install<K: Base>(core: &Core<K>, stock: &Stock) -> Result<(), String> {
    let mut parts = core.stock_flash.lock().await;
    let parts = parts
        .as_mut()
        .ok_or("This device cannot install stock firmware.")?;
    for i in [EXTRA, BASE, PROG, CORE] {
        write(&mut parts[i], i, stock).await?;
    }
    core.store.lock(|c| c.factory_reset(&[]));
    core.flush().await;
    write(&mut parts[BOOT], BOOT, stock).await
}

async fn write<F: NorFlash>(flash: &mut F, i: usize, stock: &Stock) -> Result<(), String> {
    let name = PARTITIONS[i].name;
    let image = stock.image(i);
    let mut error = None;
    for _ in 0..ATTEMPTS {
        match golden::write_partition(flash, &image.header, &image.body).await {
            Ok(outcome) => {
                let done = match outcome {
                    Outcome::Updated => "written",
                    Outcome::Unchanged => "unchanged",
                };
                log::info!("stock: {name} {done}");
                return Ok(());
            }
            Err(e) => {
                log::error!("stock: {name}: {e}");
                error = Some(e);
            }
        }
    }
    Err(format!(
        "Writing the stock {name} partition failed: {}",
        error.unwrap()
    ))
}
