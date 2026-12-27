//! Shared Sega Dreamcast hardware contracts: physical memory map, clock
//! domains, cycle accounting, HOLLY interrupt bitmasks, DMA contracts,
//! subsystem traits, Base settings types, and zero-cost extra plug points.
//!
//! Every subsystem crate (`dc-holly`, `dc-pvr`, `dc-pvr-vk`, `dc-aica`,
//! `dc-maple`, `dc-gdrom`, `dc-bios`) depends on `dc-bus` and never on one
//! another (except `dc-pvr-vk -> dc-pvr`), keeping the dependency graph
//! strictly acyclic so all subsystems can be developed in parallel.
#![forbid(unsafe_code)]

pub mod clock;
pub mod config;
pub mod dma;
pub mod extras;
pub mod irq;
pub mod map;
pub mod state;
pub mod traits;

pub use clock::{
    AICA_CRYSTAL_HZ, AUDIO_HZ, Cycle, Deadline, Domain, HOLLY_HZ, NEVER, PVR_HZ, SH4_HZ, Timed,
};
pub use config::{
    Broadcast, CableType, CpuMode, DeinterlaceMode, DiscSpeed, GpuMode, Language, PowerOn,
    PvrRenderConfig, Region, TextureFilter,
};
pub use dma::{DmaDirection, DmaMemory, DmaRequest, HollyDmaChannel};
pub use extras::{
    ExtraHooks, HdPackHook, TexUpscaleHook, TextureKey, VmuOverlayHook, WidescreenHook,
};
pub use irq::{IrqController, IrqLevel, isterr, istext, istnrm};
pub use traits::{
    AicaInterface, BiosInterface, BiosSyscall, ControllerInput, DiscFormat, DiscIdentity, DiscKind,
    DiscSource, GdromDrive, MapleBusInterface, MapleDevice, MaplePort, MapleSlot, PvrBackend,
    PvrFrame, RumbleState, TrackEntry, VMU_FLASH_SIZE, VMU_LCD_HEIGHT, VMU_LCD_WIDTH, VmuLcdFrame,
    controller_buttons,
};
