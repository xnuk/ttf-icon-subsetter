use std::collections::BTreeMap;
use std::{env, fs, ops};

use write_fonts::read::{FontRef, TableProvider};
use write_fonts::types::GlyphId;

mod writer {
	use std::collections::BTreeMap;

	use write_fonts::from_obj::ToOwnedTable;
	use write_fonts::{FontBuilder, OffsetMarker};

	use write_fonts::read::tables::{
		glyf::Glyph as GlyphRef, post::Post as PostRef,
	};
	use write_fonts::read::{FontRef, TableProvider};

	use write_fonts::tables::{
		cmap::{Cmap, CmapSubtable, EncodingRecord, PlatformId},
		glyf::{GlyfLocaBuilder, Glyph, SimpleGlyph},
		head::{Flags as HeadFlags, Head},
		hhea::Hhea,
		hmtx::{Hmtx, LongMetric},
		maxp::Maxp,
		name::{Name, NameRecord},
		os2::{Os2, SelectionFlags},
		post::Post,
	};
	use write_fonts::types::{GlyphId, NameId, Version16Dot16};

	fn name() -> Name {
		fn win_record(id: NameId, s: &str) -> NameRecord {
			NameRecord::new(3, 1, 1033, id, OffsetMarker::new(s.to_owned()))
		}

		let font_name = "FFXIVJobIcons";
		let mut records = vec![
			win_record(NameId::FAMILY_NAME, font_name),
			win_record(NameId::SUBFAMILY_NAME, "Regular"),
			win_record(NameId::UNIQUE_ID, font_name),
			win_record(NameId::FULL_NAME, font_name),
			win_record(NameId::VERSION_STRING, "Version 1.0"),
			win_record(NameId::POSTSCRIPT_NAME, font_name),
		];

		records.sort_unstable_by_key(|record| {
			[
				record.platform_id,
				record.encoding_id,
				record.language_id,
				record.name_id.to_u16(),
			]
		});

		Name::new(records)
	}

	fn post(old: &PostRef) -> Post {
		let mut ret: Post = old.to_owned_table();
		ret.version = Version16Dot16::VERSION_3_0;
		ret.num_glyphs = None;
		ret.glyph_name_index = None;
		ret.string_data = None;

		ret
	}

	fn maxp(num_glyphs: u16, max_points: u16, max_contours: u16) -> Maxp {
		Maxp {
			num_glyphs,
			max_points: Some(max_points),
			max_contours: Some(max_contours),
			max_composite_points: Some(0),
			max_composite_contours: Some(0),
			max_zones: Some(2),
			max_twilight_points: Some(0),
			max_storage: Some(0),
			max_function_defs: Some(0),
			max_instruction_defs: Some(0),
			max_stack_elements: Some(0),
			max_size_of_instructions: Some(0),
			max_component_elements: Some(0),
			max_component_depth: Some(0),
		}
	}

	const UNICODE_OFFSET: u16 = 0xF000;

	fn cmap(glyph_ids: &BTreeMap<u8, GlyphId>) -> Cmap {
		let mut start = Vec::new();
		let mut end = Vec::new();
		let mut delta = Vec::new();

		let mut entries = glyph_ids.iter().peekable();
		while let Some((&offset, &id)) = entries.next() {
			let mut last = (offset, id);
			while let Some(&(&offset, &id)) = entries.peek()
				&& last.0 + 1 == offset
				&& last.1.to_u32() + 1 == id.to_u32()
			{
				last = (offset, id);
				entries.next();
			}

			let start_char = UNICODE_OFFSET + offset as u16;
			start.push(start_char);
			end.push(UNICODE_OFFSET + last.0 as u16);
			delta.push((id.to_u32() as u16).wrapping_sub(start_char) as i16);
		}

		// last segment
		start.push(0xFFFF);
		end.push(0xFFFF);
		delta.push(1); // 0 - 0xFFFF = 1 (mod 65536)

		let len = start.len();

		let subtable =
			CmapSubtable::format_4(0, end, start, delta, vec![0; len], vec![]);

		let record = EncodingRecord::new(PlatformId::Windows, 1, subtable);
		Cmap::new(vec![record])
	}

	pub fn make_subfont(
		old_font: &FontRef<'_>,
		glyph_ids: &BTreeMap<u8, GlyphId>,
	) -> anyhow::Result<Vec<u8>> {
		if glyph_ids.is_empty() {
			return Err(anyhow::anyhow!("We don't accept empty subfont"));
		}

		let mut remap = BTreeMap::<GlyphId, GlyphId>::new();

		let zero = [GlyphId::new(0)];

		let old_hmtx = old_font.hmtx()?;
		let (glyf, loca) = old_font.selected_glyf_loca(None)?;

		let mut metrics = Vec::with_capacity(glyph_ids.len() + 1);

		let mut adv_max = u16::MIN;
		let mut min_lsb = i32::MAX;
		let mut min_rsb = i32::MAX;
		let mut x_max_extent = i32::MIN;

		let mut max_points = 0u16;
		let mut max_contours = 0u16;

		let (mut bx_min, mut by_min, mut bx_max, mut by_max) =
			(i32::MAX, i32::MAX, i32::MIN, i32::MIN);

		let mut builder = GlyfLocaBuilder::new();

		let mut next_id = 0;

		for &id in zero.iter().chain(glyph_ids.values()) {
			if remap.contains_key(&id) {
				continue;
			}

			let Some(advance) = old_hmtx.advance(id) else {
				return Err(anyhow::anyhow!("{id:?} not found in hmtx"));
			};
			adv_max = adv_max.max(advance);

			let Some(glyph) = loca.get(id, &glyf) else {
				return Err(anyhow::anyhow!("{id:?} not found in glyf"));
			};

			let lsb = match glyph.glyph() {
				Some(GlyphRef::Simple(glyph)) => {
					if glyph.instruction_length() > 0 {
						return Err(anyhow::anyhow!(
							"hinting exists for {id:?}"
						));
					}

					max_points = max_points.max(glyph.num_points() as _);
					max_contours =
						max_contours.max(glyph.number_of_contours() as _);

					let mut owned: SimpleGlyph = glyph.to_owned_table();
					owned.recompute_bounding_box();
					builder.add_glyph(&owned)?;

					if glyph.number_of_contours() > 0 {
						let bbox = &owned.bbox;
						let [x_min, y_min, x_max, y_max] = [
							bbox.x_min as i32,
							bbox.y_min as _,
							bbox.x_max as _,
							bbox.y_max as _,
						];

						min_lsb = min_lsb.min(x_min);
						min_rsb = min_rsb.min(advance as i32 - x_max);
						x_max_extent = x_max_extent.max(x_max);

						bx_min = bx_min.min(x_min);
						by_min = by_min.min(y_min);
						bx_max = bx_max.max(x_max);
						by_max = by_max.max(y_max);

						x_min as i16
					} else {
						0
					}
				}
				None => {
					builder.add_glyph(&Glyph::Empty)?;
					0
				}
				_ => {
					return Err(anyhow::anyhow!("{id:?} is not simple glyph"));
				}
			};

			metrics.push(LongMetric::new(advance, lsb));
			remap.insert(id, GlyphId::new(next_id));
			next_id += 1;
		}

		if min_lsb == i32::MAX {
			return Err(anyhow::anyhow!("no glyph in subset"));
		}

		let new_glyph_ids: Option<BTreeMap<u8, GlyphId>> = glyph_ids
			.iter()
			.map(|(key, value)| {
				remap.get(value).map(|&new_value| (*key, new_value))
			})
			.collect();

		let Some(new_glyph_ids) = new_glyph_ids else {
			return Err(anyhow::anyhow!("remapping failed"));
		};

		if new_glyph_ids.is_empty() {
			return Err(anyhow::anyhow!("It will make empty subfont"));
		}

		let cmap = cmap(&new_glyph_ids);

		let glyph_len = metrics.len() as u16;

		let (glyf, loca, fmt) = builder.build();

		let mut hhea: Hhea = old_font.hhea()?.to_owned_table();
		let mut head: Head = old_font.head()?.to_owned_table();

		let h = (head.units_per_em as i32) * 8 / 5; // 1.6em
		let ascent = (h + by_min + by_max + 1).div_euclid(2);
		let descent = ascent - h;

		hhea.ascender = (ascent as i16).into();
		hhea.descender = (descent as i16).into();
		hhea.line_gap = 0.into();

		hhea.number_of_h_metrics = glyph_len;
		hhea.advance_width_max = adv_max.into();
		hhea.min_left_side_bearing = (min_lsb as i16).into();
		hhea.min_right_side_bearing = (min_rsb as i16).into();
		hhea.x_max_extent = (x_max_extent as i16).into();

		head.x_min = bx_min as _;
		head.y_min = by_min as _;
		head.x_max = bx_max as _;
		head.y_max = by_max as _;
		head.index_to_loc_format = fmt as _;
		head.flags |= HeadFlags::LSB_AT_X_0;

		let post = post(&old_font.post()?);
		let name = name();

		// version is auto-detected.
		let mut os2: Os2 = old_font.os2()?.to_owned_table();

		os2.us_first_char_index = UNICODE_OFFSET
			+ (*new_glyph_ids.first_key_value().unwrap().0) as u16;
		os2.us_last_char_index = UNICODE_OFFSET
			+ (*new_glyph_ids.last_key_value().unwrap().0) as u16;

		os2.ul_unicode_range_1 = 0;
		os2.ul_unicode_range_2 = 1 << 28; // bit 60: PUA
		os2.ul_unicode_range_3 = 0;
		os2.ul_unicode_range_4 = 0;

		let adv_nz: Box<[u32]> = metrics
			.iter()
			.map(|m| m.advance as u32)
			.filter(|&a| a != 0)
			.collect();
		os2.x_avg_char_width =
			(adv_nz.iter().sum::<u32>() / adv_nz.len() as u32) as _;

		os2.sx_height = Some(0);
		os2.s_cap_height = Some(0);
		os2.us_max_context = Some(0);
		os2.us_default_char = Some(0);
		os2.us_break_char = Some(0x20);
		os2.us_lower_optical_point_size = None;
		os2.us_upper_optical_point_size = None;

		os2.fs_selection |= SelectionFlags::USE_TYPO_METRICS;
		os2.s_typo_line_gap = 0;
		os2.s_typo_ascender = ascent as _;
		os2.s_typo_descender = descent as _;
		os2.us_win_ascent = ascent.max(by_max).max(0) as _;
		os2.us_win_descent = (-descent).max(-by_min).max(0) as _;

		let hmtx = Hmtx::new(metrics, vec![]);
		let maxp = maxp(glyph_len, max_points, max_contours);

		Ok(FontBuilder::new()
			.add_table(&os2)?
			.add_table(&cmap)?
			.add_table(&glyf)?
			.add_table(&head)?
			.add_table(&hhea)?
			.add_table(&hmtx)?
			.add_table(&loca)?
			.add_table(&maxp)?
			.add_table(&name)?
			.add_table(&post)?
			.build())
	}
}

fn main() -> anyhow::Result<()> {
	let mut args = env::args_os().skip(1);
	let Some(path) = args.next() else {
		return Err(anyhow::anyhow!("Usage: subset INPUT [OUTPUT]"));
	};

	let outpath = args.next();

	let data = fs::read(&path)?;
	let font = FontRef::new(&data)?;

	let post = font.post()?;
	let glyph_ids: BTreeMap<u8, GlyphId> = post
		.glyph_names()
		.filter_map(|(id, name)| {
			let num: u8 = name.strip_prefix("class_job_")?.parse().ok()?;
			Some((num, id))
		})
		.collect();

	let ranges = {
		let mut ranges = Vec::<ops::RangeInclusive<u8>>::new();
		for &key in glyph_ids.keys() {
			if let Some(last_range) = ranges.last_mut()
				&& *last_range.end() + 1 == key
			{
				*last_range = (*last_range.start())..=key;
			} else {
				ranges.push(key..=key);
			}
		}
		ranges
	};

	println!("{ranges:?}");

	if let Some(outpath) = outpath {
		let out = writer::make_subfont(&font, &glyph_ids)?;
		fs::write(outpath, out)?;
		println!("file has been written");
	}

	Ok(())
}
