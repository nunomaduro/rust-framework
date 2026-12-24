use serde_json::{Value, json};

/// A device to visit a page on, with [`PendingPage::on`](super::PendingPage::on).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Device {
    /// A desktop computer with a sharp screen of 1728 by 1117 pixels.
    Desktop,
    /// A phone of 375 by 812 pixels.
    Mobile,
    /// An iPhone 15, of 393 by 852 pixels.
    IPhone15,
    /// An iPhone SE, of 375 by 667 pixels.
    IPhoneSe,
    /// An iPad Pro with a 12.9-inch screen, of 1024 by 1366 pixels.
    IPadPro,
    /// An iPad mini, of 744 by 1133 pixels.
    IPadMini,
    /// A Pixel 8, of 412 by 915 pixels.
    Pixel8,
    /// A Galaxy S24 Ultra, of 412 by 891 pixels.
    GalaxyS24Ultra,
}

impl Device {
    pub(super) const fn size(self) -> (u32, u32) {
        match self {
            Self::Desktop => (1728, 1117),
            Self::Mobile => (375, 812),
            Self::IPhone15 => (393, 852),
            Self::IPhoneSe => (375, 667),
            Self::IPadPro => (1024, 1366),
            Self::IPadMini => (744, 1133),
            Self::Pixel8 => (412, 915),
            Self::GalaxyS24Ultra => (412, 891),
        }
    }

    pub(super) fn screen(self) -> Value {
        let ratio = match self {
            Self::Desktop | Self::Mobile | Self::IPhoneSe | Self::IPadPro | Self::IPadMini => 2.0,
            Self::Pixel8 => 2.625,
            Self::IPhone15 => 3.0,
            Self::GalaxyS24Ultra => 3.5,
        };

        json!({ "deviceScaleFactor": ratio, "mobile": self.has_touch() })
    }

    pub(super) fn has_touch(self) -> bool {
        self != Self::Desktop
    }
}
