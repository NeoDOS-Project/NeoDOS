
/// Updates mobjs touching a moving sector; returns `(blocked, crush_victims)`.
pub fn change_sector(level: &mut Level, sector_idx: usize, _crush: bool) -> (bool, Vec<MobjId>) {
    let mut blocked = false;
    let mut crush_victims = Vec::new();
    let ids = level.mobjs.active_ids();

    let sector_bbox = level.map.sectors[sector_idx].bbox;

    for id in ids {
        let Some((x, y, z, radius, height, flags, sector)) = level
            .mobjs
            .get(id)
            .map(|m| (m.x, m.y, m.z, m.radius, m.height, m.flags, m.sector))
        else {
            continue;
        };

        // Cheap rejection first: only things inside or touching the moved
        // sector are affected (vanilla walks the sector's blockbox).
        if sector != sector_idx {
            let thing_box = BBox {
                left: x - radius,
                right: x + radius,
                bottom: y - radius,
                top: y + radius,
            };
            if !thing_box.overlaps(&sector_bbox)
                || !sector_touches_bbox(&level.map, sector_idx, x, y, radius)
            {
                continue;
            }
        }

        let check = check_position(level, id, x, y);
        let fits = check.ceiling_z - check.floor_z >= height;

        if let Some(mo) = level.mobjs.get_mut(id) {
            mo.floor_z = check.floor_z;
            mo.ceiling_z = check.ceiling_z;
            if mo.z < check.floor_z {
                mo.z = check.floor_z;
            }
            if mo.z + height > check.ceiling_z {
                mo.z = check.ceiling_z - height;
            }
        }

        if fits {
            continue;
        }
        if (flags & flags::MF_CORPSE) != 0 {
            continue;
        }
        if (flags & flags::MF_DROPPED) != 0 {
            level.mobjs.remove(id);
            continue;
        }
        if (flags & flags::MF_SHOOTABLE) == 0 {
            continue;
        }
        blocked = true;
        if z + height > check.ceiling_z || check.ceiling_z - check.floor_z < height {
            crush_victims.push(id);
        }
    }

    (blocked, crush_victims)
}

fn sector_touches_bbox(
    map: &RenderMap,
    sector_idx: usize,
    x: Fixed,
    y: Fixed,
    radius: Fixed,
) -> bool {
    let bbox = BBox {
        left: x - radius,
        right: x + radius,
        bottom: y - radius,
        top: y + radius,
    };
    for &line_idx in &map.sectors[sector_idx].lines {
        let ld = &map.linedefs[line_idx];
        if bbox.overlaps(&ld.bbox) && box_on_line_side(&bbox, map, line_idx) == -1 {
            return true;
        }
    }
    false
}
