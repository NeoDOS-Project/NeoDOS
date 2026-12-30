use core::fmt;
use core::ops::{Add, AddAssign, Div, Mul, Neg, Sub, SubAssign};

use crate::tables::{FINESINE, FINETANGENT, TANTOANGLE};

/// 16.16 signed fixed-point number matching DOOM's `fixed_t`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fixed(pub i32);

impl Fixed {
    pub const FRACBITS: u32 = 16;
    pub const FRACUNIT: i32 = 1 << Self::FRACBITS;
    pub const ZERO: Self = Self(0);
    pub const ONE: Self = Self(Self::FRACUNIT);
    pub const MIN: Self = Self(i32::MIN);
    pub const MAX: Self = Self(i32::MAX);

    #[inline]
    pub const fn from_int(v: i32) -> Self {
        Self(v.wrapping_shl(Self::FRACBITS))
    }

    #[inline]
    pub const fn from_raw(raw: i32) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn to_int(self) -> i32 {
        self.0 >> Self::FRACBITS
    }

    #[inline]
    pub const fn raw(self) -> i32 {
        self.0
    }

    #[inline]
    pub const fn abs(self) -> Self {
        Self(self.0.saturating_abs())
    }

    #[inline]
    pub fn clamp(self, min: Self, max: Self) -> Self {
        if self < min {
            min
        } else if self > max {
            max
        } else {
            self
        }
    }
}

impl fmt::Display for Fixed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.4}", self.0 as f64 / Self::FRACUNIT as f64)
    }
}

// Wrap on add/sub/neg so 16.16 coordinate deltas never panic in debug builds, matching C.
impl Add for Fixed {
    type Output = Self;

    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self(self.0.wrapping_add(rhs.0))
    }
}

impl AddAssign for Fixed {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        self.0 = self.0.wrapping_add(rhs.0);
    }
}

impl Sub for Fixed {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self(self.0.wrapping_sub(rhs.0))
    }
}

impl SubAssign for Fixed {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        self.0 = self.0.wrapping_sub(rhs.0);
    }
}

impl Neg for Fixed {
    type Output = Self;

    #[inline]
    fn neg(self) -> Self {
        Self(self.0.wrapping_neg())
    }
}

impl Mul for Fixed {
    type Output = Self;

    #[inline]
    fn mul(self, rhs: Self) -> Self {
        Self(((self.0 as i64 * rhs.0 as i64) >> Self::FRACBITS) as i32)
    }
}

impl Div for Fixed {
    type Output = Self;

    #[inline]
    fn div(self, rhs: Self) -> Self {
        // Guard matches C `FixedDiv`: saturates instead of trapping when |a/b| >= 2^14 or b == 0.
        if (self.0.unsigned_abs() >> 14) >= rhs.0.unsigned_abs() {
            if (self.0 ^ rhs.0) < 0 {
                Self::MIN
            } else {
                Self::MAX
            }
        } else {
            Self((((self.0 as i64) << Self::FRACBITS) / (rhs.0 as i64)) as i32)
        }
    }
}

/// Binary Angle Measurement (BAM) matching DOOM's `angle_t`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Angle(pub u32);

impl Angle {
    pub const ZERO: Self = Self(0);
    pub const ANG45: Self = Self(0x2000_0000);
    pub const ANG90: Self = Self(0x4000_0000);
    pub const ANG180: Self = Self(0x8000_0000);
    pub const ANG270: Self = Self(0xC000_0000);
    pub const FINEANGLES: usize = 8192;
    pub const FINEMASK: usize = Self::FINEANGLES - 1;
    pub const ANGLETOFINESHIFT: u32 = 19;

    #[inline]
    pub const fn fine_index(self) -> usize {
        (self.0 >> Self::ANGLETOFINESHIFT) as usize
    }

    #[inline]
    pub fn sin(self) -> Fixed {
        Fixed(FINESINE[self.fine_index()])
    }

    #[inline]
    pub fn cos(self) -> Fixed {
        // `FINESINE` has 10240 entries (`5 * FINEANGLES / 4`), so +FINEANGLES/4 stays in bounds.
        Fixed(FINESINE[self.fine_index() + Self::FINEANGLES / 4])
    }

    #[inline]
    pub fn tan(self) -> Fixed {
        // `FINETANGENT` is shifted by +90 deg so index 2048 corresponds to 0 deg.
        let idx = (self.0.wrapping_add(Self::ANG90.0) >> Self::ANGLETOFINESHIFT) & 4095;
        Fixed(FINETANGENT[idx as usize])
    }
}

impl Add for Angle {
    type Output = Self;

    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self(self.0.wrapping_add(rhs.0))
    }
}

impl AddAssign for Angle {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        self.0 = self.0.wrapping_add(rhs.0);
    }
}

impl Sub for Angle {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self(self.0.wrapping_sub(rhs.0))
    }
}

impl SubAssign for Angle {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        self.0 = self.0.wrapping_sub(rhs.0);
    }
}

impl Neg for Angle {
    type Output = Self;

    #[inline]
    fn neg(self) -> Self {
        Self(self.0.wrapping_neg())
    }
}

/// Maps `num / den` into `[0, 2048]` for `TANTOANGLE` indexing, matching `SlopeDiv`.
#[inline]
pub fn slope_div(num: u32, den: u32) -> usize {
    const SLOPERANGE: u32 = 2048;
    if den < 512 {
        return SLOPERANGE as usize;
    }
    let ans = num.wrapping_shl(3) / (den >> 8);
    ans.min(SLOPERANGE) as usize
}

/// Computes the BAM angle from `(0, 0)` to `(dx, dy)`, matching `R_PointToAngle2`.
pub fn point_to_angle(dx: Fixed, dy: Fixed) -> Angle {
    if dx.0 == 0 && dy.0 == 0 {
        return Angle::ZERO;
    }
    let ax = dx.0.unsigned_abs();
    let ay = dy.0.unsigned_abs();

    match (dx.0 >= 0, dy.0 >= 0) {
        (true, true) => {
            if ax > ay {
                Angle(TANTOANGLE[slope_div(ay, ax)])
            } else {
                // `ANG90 - 1` avoids wrapping across 90 degrees when `slope_div == 0`.
                Angle(Angle::ANG90.0 - 1 - TANTOANGLE[slope_div(ax, ay)])
            }
        }
        (true, false) => {
            if ax > ay {
                Angle(TANTOANGLE[slope_div(ay, ax)].wrapping_neg())
            } else {
                Angle(Angle::ANG270.0.wrapping_add(TANTOANGLE[slope_div(ax, ay)]))
            }
        }
        (false, true) => {
            if ax > ay {
                Angle(Angle::ANG180.0 - 1 - TANTOANGLE[slope_div(ay, ax)])
            } else {
                Angle(Angle::ANG90.0.wrapping_add(TANTOANGLE[slope_div(ax, ay)]))
            }
        }
        (false, false) => {
            if ax > ay {
                Angle(Angle::ANG180.0.wrapping_add(TANTOANGLE[slope_div(ay, ax)]))
            } else {
                Angle(Angle::ANG270.0 - 1 - TANTOANGLE[slope_div(ax, ay)])
            }
        }
    }
}

/// Fast octant-based distance approximation matching DOOM's `P_AproxDistance`.
#[inline]
pub fn aprox_distance(dx: Fixed, dy: Fixed) -> Fixed {
    let ax = dx.0.unsigned_abs();
    let ay = dy.0.unsigned_abs();
    let min_half = ax.min(ay) >> 1;
    Fixed(ax.wrapping_add(ay).wrapping_sub(min_half) as i32)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BBox {
    pub top: Fixed,
    pub bottom: Fixed,
    pub left: Fixed,
    pub right: Fixed,
}

impl BBox {
    pub const fn empty() -> Self {
        Self {
            top: Fixed::MIN,
            bottom: Fixed::MAX,
            left: Fixed::MAX,
            right: Fixed::MIN,
        }
    }

    pub fn from_segment(x1: Fixed, y1: Fixed, x2: Fixed, y2: Fixed) -> Self {
        let mut bbox = Self::empty();
        bbox.add_point(x1, y1);
        bbox.add_point(x2, y2);
        bbox
    }

    pub fn add_point(&mut self, x: Fixed, y: Fixed) {
        if x < self.left {
            self.left = x;
        }
        if x > self.right {
            self.right = x;
        }
        if y < self.bottom {
            self.bottom = y;
        }
        if y > self.top {
            self.top = y;
        }
    }

    #[inline]
    pub fn overlaps(&self, other: &Self) -> bool {
        !(self.right < other.left
            || self.left > other.right
            || self.top < other.bottom
            || self.bottom > other.top)
    }
}

const RND_TABLE: [u8; 256] = [
    0, 8, 109, 220, 222, 241, 149, 107, 75, 248, 254, 140, 16, 66, 74, 21, 211, 47, 80, 242, 154,
    27, 205, 128, 161, 89, 77, 36, 95, 110, 85, 48, 212, 140, 211, 249, 22, 79, 200, 50, 28, 188,
    52, 140, 202, 120, 68, 145, 62, 70, 184, 190, 91, 197, 152, 224, 149, 104, 25, 178, 252, 182,
    202, 182, 141, 197, 4, 81, 181, 242, 145, 42, 39, 227, 156, 198, 225, 193, 219, 93, 122, 175,
    249, 0, 175, 143, 70, 239, 46, 246, 163, 53, 163, 109, 168, 135, 2, 235, 25, 92, 20, 145, 138,
    77, 69, 166, 78, 176, 173, 212, 166, 113, 94, 161, 41, 50, 239, 49, 111, 164, 70, 60, 2, 37,
    171, 75, 136, 156, 11, 56, 42, 146, 138, 229, 73, 146, 77, 61, 98, 196, 135, 106, 63, 197, 195,
    86, 96, 203, 113, 101, 170, 247, 181, 113, 80, 250, 108, 7, 255, 237, 129, 226, 79, 107, 112,
    166, 103, 241, 24, 223, 239, 120, 198, 58, 60, 82, 128, 3, 184, 66, 143, 224, 145, 224, 81,
    206, 163, 45, 63, 90, 168, 114, 59, 33, 159, 95, 28, 139, 123, 98, 125, 196, 15, 70, 194, 253,
    54, 14, 109, 226, 71, 17, 161, 93, 186, 87, 244, 138, 20, 52, 123, 251, 26, 36, 17, 46, 52,
    231, 232, 76, 31, 221, 84, 37, 216, 165, 212, 106, 197, 242, 98, 43, 39, 175, 254, 145, 190,
    84, 118, 222, 187, 136, 120, 163, 236, 249,
];

/// Deterministic DOOM RNG with separate simulation (`p_random`) and UI (`m_random`) streams.
#[derive(Clone, Debug, Default)]
pub struct Rng {
    rnd_index: u8,
    prnd_index: u8,
}

impl Rng {
    pub const fn new() -> Self {
        Self {
            rnd_index: 0,
            prnd_index: 0,
        }
    }

    pub fn p_random(&mut self) -> u8 {
        self.prnd_index = self.prnd_index.wrapping_add(1);
        RND_TABLE[self.prnd_index as usize]
    }

    pub fn m_random(&mut self) -> u8 {
        self.rnd_index = self.rnd_index.wrapping_add(1);
        RND_TABLE[self.rnd_index as usize]
    }

    pub fn clear(&mut self) {
        self.rnd_index = 0;
        self.prnd_index = 0;
    }
}

