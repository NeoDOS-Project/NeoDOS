use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::ops::Range;
use libneodos::fs::File;
use libneodos::mem;
use libneodos::syscall::{self, ObInfoClass};


include!("wad_parts/part1.rs");
include!("wad_parts/part2.rs");
