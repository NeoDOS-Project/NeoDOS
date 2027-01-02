//! Module registry.

mod about;
mod certificates;
mod clock;
mod keyboard;
mod locale;
mod power;
mod system;
mod timezone;
mod update;

pub use about::AboutModule;
pub use certificates::CertificatesModule;
pub use clock::ClockModule;
pub use keyboard::KeyboardModule;
pub use locale::LocaleModule;
pub use power::PowerModule;
pub use system::SystemModule;
pub use timezone::TimeZoneModule;
pub use update::UpdateModule;
