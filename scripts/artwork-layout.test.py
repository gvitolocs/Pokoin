#!/usr/bin/env python3
"""Artwork layout: leftover OCR + pixels, not CLIP inherit or Secret Rare."""
from __future__ import annotations

import contextlib
import io
import os
import sys
import tempfile
import traceback
import types
import unittest
from pathlib import Path
from unittest import mock

from PIL import Image, ImageDraw

from importlib.machinery import SourceFileLoader

MOD = SourceFileLoader(
    "artwork_layout",
    str(Path(__file__).resolve().parent / "artwork-layout.py"),
).load_module()

NVME_LEFTOVERS = Path("/home/nez/data/pokoin-leftovers/objects")
NVME = Path("/home/nez/Projects/Startup/Pokoin/pokoin-hub/PokoinTest/index/cdn_images")
OBJECTS = Path("/home/nez/mnt/mybook/pokoin-pi-card-images/objects")


def leftover_roots() -> tuple[Path, ...]:
    return (
        NVME_LEFTOVERS,
        NVME,
        NVME.parent / "cdn_images_delta",
        Path("/home/nez/data/pokoin-artwork-layout-objects"),
    )


def leftover(*names: str) -> Path | None:
    for root in leftover_roots():
        for name in names:
            path = root / name
            if path.is_file():
                return path
    return None


def leftover_ct(ct_id: int | str) -> Path | None:
    prefix = f"{int(ct_id)}_"
    for root in leftover_roots():
        if not root.is_dir():
            continue
        hits = sorted(
            path
            for path in root.glob(f"{prefix}*")
            if path.suffix.lower() in {".jpg", ".jpeg"}
        )
        if hits:
            return hits[0]
    return None


def paint_window_card():
    im = Image.new("RGB", (500, 700), (30, 34, 48))
    draw = ImageDraw.Draw(im)
    draw.rectangle((0, 0, 499, 90), fill=(18, 20, 28))
    draw.rectangle((40, 100, 460, 330), fill=(70, 140, 90))
    draw.rectangle((40, 360, 460, 640), fill=(236, 210, 90))
    return im


def paint_bleed_card():
    im = Image.new("RGB", (500, 700), (90, 130, 190))
    draw = ImageDraw.Draw(im)
    draw.ellipse((40, 40, 460, 620), fill=(160, 90, 200))
    return im


def paint_type_panel_card():
    im = Image.new("RGB", (500, 700), (200, 210, 220))
    draw = ImageDraw.Draw(im)
    draw.rectangle((40, 90, 460, 330), fill=(70, 140, 90))
    draw.rectangle((40, 360, 460, 640), fill=(121, 187, 230))
    return im


class CatalogLayout(unittest.TestCase):
    def test_prize_pack_title_is_not_bleed(self):
        self.assertEqual(
            MOD.catalog_layout("Mega Eelektross ex", "Ultra Rare | 061/217"),
            "window",
        )
        self.assertEqual(
            MOD.catalog_layout("N's Zoroark ex", "098/159"),
            "window",
        )

    def test_paldean_fates_shiny_rare_is_window_hidden_fates_sv_is_bleed(self):
        self.assertEqual(
            MOD.catalog_layout("Dolliv", "Shiny Rare | 103/091"),
            "window",
        )
        self.assertEqual(
            MOD.catalog_layout("Diancie", "Shiny Rare | SV36/SV94"),
            "window",
        )
        layout, source = MOD.decide_layout(
            "window", "bleed", "no_chrome", "Shiny Rare | SV86/SV94", "Lady",
        )
        self.assertEqual(layout, "bleed")
        self.assertTrue(source.startswith("geometry:"))

    def test_radiant_overrides_timid_bleed_geometry(self):
        layout, source = MOD.decide_layout(
            "window",
            "bleed",
            "no_chrome",
            "Shiny Rare | 046/071",
            "Radiant Hisuian Sneasler",
        )
        self.assertEqual(layout, "window")
        self.assertEqual(source, "catalog_radiant")

    def test_reverse_foil_catalog_stays_window(self):
        self.assertEqual(
            MOD.catalog_layout("Quaxly", "CSV9C | Master Ball Reverse | 048/208"),
            "window",
        )
        self.assertEqual(
            MOD.catalog_layout("Hop's Cramorant", "Poké Ball Reverse Holo | 143/193"),
            "window",
        )

    def test_reverse_foil_overrides_timid_bleed_geometry(self):
        layout, source = MOD.decide_layout(
            "window", "bleed", "no_chrome", "Poké Ball Reverse Holo | 143/193",
        )
        self.assertEqual(layout, "window")
        self.assertEqual(source, "catalog_reverse")
        self.assertEqual(MOD.catalog_layout("Charmander", "MEP 038"), "bleed")
        self.assertEqual(MOD.catalog_layout("Chikorita", "Promo | MEP 046"), "bleed")
        self.assertEqual(MOD.catalog_layout("Quaxly", "MEP 063"), "bleed")
        self.assertEqual(MOD.catalog_layout("Mega Venusaur ex", "MEP 013"), "window")
        self.assertEqual(MOD.catalog_layout("Chikorita", "Cosmos Holo | MEP 069"), "window")
        self.assertEqual(MOD.catalog_layout("Chikorita", "104/M-P"), "bleed")
        self.assertEqual(MOD.catalog_layout("Sprigatito", "M-P 125"), "bleed")
        self.assertEqual(MOD.catalog_layout("Quaxly", "019/M-P"), "window")

    def test_secret_rare_token_is_not_a_layout(self):
        self.assertEqual(
            MOD.catalog_layout("Squirtle", "29/149"),
            "window",
        )
        self.assertEqual(
            MOD.catalog_layout("Cinderace VMAX", "Secret Rare | 194/192"),
            "bleed",
        )
        self.assertEqual(
            MOD.catalog_layout("Altaria", "Secret Rare | 152/149"),
            "window",
        )
        self.assertEqual(
            MOD.catalog_layout("Mysterious Treasure", "Secret Rare | 145/131"),
            "window",
        )

    def test_gold_secret_catalog_is_bleed(self):
        self.assertEqual(
            MOD.catalog_layout("Mysterious Treasure", "Gold Secret Rare | 145/131"),
            "bleed",
        )
        self.assertEqual(
            MOD.catalog_layout("Electrocharger", "Gold Secret Rare | 193/181"),
            "bleed",
        )
        self.assertEqual(
            MOD.catalog_layout("Electropower", "Gold Secret Rare | 232/214"),
            "bleed",
        )

    def test_break_name_is_landscape(self):
        self.assertEqual(MOD.catalog_layout("Greninja BREAK", "017/122"), "landscape")
        self.assertEqual(MOD.catalog_layout("Call of Legends", "1/95"), "window")


class DecideLayout(unittest.TestCase):
    def test_xy_full_art_keeps_catalog_bleed_on_yellow_border(self):
        layout, source = MOD.decide_layout("bleed", "window", "era_border")
        self.assertEqual(layout, "bleed")
        self.assertEqual(source, "catalog_bleed")

    def test_rules_panel_overrides_catalog_bleed(self):
        layout, source = MOD.decide_layout("bleed", "window", "rules_panel")
        self.assertEqual(layout, "window")
        self.assertIn("rules_panel", source)

    def test_gold_secret_chrome_overrides_catalog_bleed(self):
        layout, source = MOD.decide_layout(
            "bleed", "window", "gold_rules", "Gold Secret Rare | 108/106",
        )
        self.assertEqual(layout, "window")
        self.assertIn("gold_rules", source)

    def test_sm_gold_trainer_era_border_stays_window_on_secret_rare(self):
        layout, source = MOD.decide_layout(
            "window", "window", "era_border", "Secret Rare | 145/131",
        )
        self.assertEqual(layout, "window")
        self.assertIn("era_border", source)

    def test_sm_gold_trainer_gold_secret_beats_era_border(self):
        layout, source = MOD.decide_layout(
            "bleed", "window", "era_border", "Gold Secret Rare | 145/131",
        )
        self.assertEqual(layout, "bleed")
        self.assertEqual(source, "catalog_bleed")

    def test_illustration_rare_gold_paint_stays_bleed(self):
        layout, source = MOD.decide_layout(
            "bleed", "window", "gold_rules", "Illustration Rare | 096/086",
        )
        self.assertEqual(layout, "bleed")
        self.assertEqual(source, "catalog_bleed")

    def test_shiny_rare_rules_panel_still_overrides(self):
        layout, source = MOD.decide_layout(
            "bleed", "window", "rules_panel", "Shiny Rare | SV6/SV94",
        )
        self.assertEqual(layout, "window")
        self.assertIn("rules_panel", source)

    def test_cream_paint_does_not_override_catalog_bleed(self):
        layout, source = MOD.decide_layout("bleed", "window", "cream_rules")
        self.assertEqual(layout, "bleed")
        self.assertEqual(source, "catalog_bleed")

    def test_name_bar_does_not_override_catalog_bleed(self):
        layout, source = MOD.decide_layout("bleed", "window", "name_bar")
        self.assertEqual(layout, "bleed")
        self.assertEqual(source, "catalog_bleed")

    def test_tag_team_gx_ultra_rare_is_bleed(self):
        layout, source = MOD.decide_layout(
            "bleed",
            "bleed",
            "no_chrome",
            "Ultra Rare | 171/181",
            "Eevee & Snorlax GX",
        )
        self.assertEqual(layout, "bleed")
        self.assertEqual(source, "agree:no_chrome")

    def test_vmax_secret_rare_full_art_stays_bleed(self):
        layout, source = MOD.decide_layout(
            "window",
            "bleed",
            "no_chrome",
            "Secret Rare | 194/192",
            "Cinderace VMAX",
        )
        self.assertEqual(layout, "bleed")
        self.assertEqual(source, "agree:no_chrome")

    def test_holo_rare_mega_ex_stays_window(self):
        layout, source = MOD.decide_layout(
            "window",
            "bleed",
            "no_art_box",
            "Holo Rare | 002/083",
            "M Venusaur ex",
        )
        self.assertEqual(layout, "window")
        self.assertEqual(source, "catalog_gx")

    def test_vmax_prize_pack_is_bleed(self):
        layout, source = MOD.decide_layout(
            "window",
            "bleed",
            "no_chrome",
            "030/203",
            "Vaporeon VMAX",
        )
        self.assertEqual(layout, "bleed")
        self.assertEqual(source, "agree:no_chrome")

    def test_mega_ex_bare_number_stays_window(self):
        layout, source = MOD.decide_layout(
            "window",
            "bleed",
            "no_art_box",
            "003/132",
            "Mega Venusaur ex",
        )
        self.assertEqual(layout, "window")
        self.assertEqual(source, "catalog_gx")

    def test_mega_ex_ultra_rare_full_art_stays_bleed(self):
        layout, source = MOD.decide_layout(
            "window",
            "bleed",
            "no_art_box",
            "Ultra Rare | 265/217",
            "Mega Froslass ex",
        )
        self.assertEqual(layout, "bleed")
        self.assertEqual(source, "geometry:no_art_box")

    def test_gx_holo_promo_stays_bleed(self):
        layout, source = MOD.decide_layout(
            "window",
            "bleed",
            "no_art_box",
            "Holo Promo | SM60",
            "Charizard GX",
        )
        self.assertEqual(layout, "bleed")
        self.assertEqual(source, "geometry:no_art_box")

    def test_stamp_ex_prefixed_collector_stays_window(self):
        layout, source = MOD.decide_layout(
            "window",
            "bleed",
            "no_chrome",
            "Stellar Crown Stamp | 030/142",
            "Blastoise ex",
        )
        self.assertEqual(layout, "window")
        self.assertEqual(source, "catalog_gx")

    def test_wcd_gx_is_bleed(self):
        layout, source = MOD.decide_layout(
            "bleed",
            "bleed",
            "no_art_box",
            "WCD 2019 | Haruki Miyamoto | 057/214",
            "Dedenne GX",
        )
        self.assertEqual(layout, "bleed")
        self.assertEqual(source, "agree:no_art_box")

    def test_regular_in_set_gx_is_bleed(self):
        for number, name in (
            ("Ultra Rare | 152/236", "Dragonite GX"),
            ("Full-Art | 036/068", "Onix GX"),
            ("Full-Art | 106/236", "Aerodactyl GX"),
            ("Full-Art | 157/236", "Aerodactyl GX"),
        ):
            layout, source = MOD.decide_layout(
                "bleed", "bleed", "no_chrome", number, name,
            )
            self.assertEqual(layout, "bleed", msg=f"{name} {number}")
            self.assertIn("no_chrome", source)

    def test_secret_slot_full_art_ex_stays_bleed(self):
        layout, source = MOD.decide_layout(
            "bleed",
            "bleed",
            "no_chrome",
            "Full-Art | 080/064",
            "Kingdra ex",
        )
        self.assertEqual(layout, "bleed")
        self.assertEqual(source, "agree:no_chrome")


class GeometryLayout(unittest.TestCase):
    def test_synthetic_window_and_bleed(self):
        layout, reason, _ = MOD.geometry_layout(paint_window_card())
        self.assertEqual(layout, "window")
        self.assertIn(reason, {"cream_rules", "name_bar"})
        layout, reason, _ = MOD.geometry_layout(paint_bleed_card())
        self.assertEqual(layout, "bleed")
        layout, reason, _ = MOD.geometry_layout(paint_type_panel_card())
        self.assertEqual(layout, "window")
        self.assertEqual(reason, "rules_panel")


class LeftoverScans(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        MOD._OCR_BY_CT = MOD.load_ocr_rows()

    def test_known_zoroark_window_and_full_art(self):
        window = leftover("314954_n-s-zoroark-ex-ultra-rare-061-100-battle-partners.jpg")
        bleed = leftover("326089_n-s-zoroark-ex-full-art-175-159-journey-together.jpg")
        prize = leftover("402440_mega-eelektross-ex.jpg")
        if window is None:
            self.skipTest("leftover replica missing")
        win = MOD.classify_scan(window, "N's Zoroark ex", "Ultra Rare | 061/100")
        fa = MOD.classify_scan(bleed, "N's Zoroark ex", "Full-Art | 175/159")
        mega = MOD.classify_scan(prize, "Mega Eelektross ex", "Ultra Rare | 061/217")
        self.assertEqual(win["layout"], "window")
        self.assertEqual(fa["layout"], "bleed")
        self.assertEqual(mega["layout"], "window")

    def test_gold_secret_mega_ex_is_window(self):
        path = leftover_ct(119311) or leftover(
            "119311_m-charizard-ex-full-v4.jpg",
            "119311_m-charizard-ex-full-v4.webp",
            "119311_m-charizard-ex-secret-rare-108-106-flashfire.jpg",
        )
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "M Charizard ex", "Gold Secret Rare | 108/106")
        self.assertEqual(hit["layout"], "window")
        self.assertEqual(hit.get("geom_reason"), "gold_rules")

    def test_sm_gold_trainer_secret_rare_leftover_is_window(self):
        treasure = leftover_ct(119579)
        charger = leftover_ct(129862)
        if treasure is None or charger is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(
            treasure, "Mysterious Treasure", "Secret Rare | 145/131",
        )
        other = MOD.classify_scan(
            charger, "Electrocharger", "Secret Rare | 193/181",
        )
        self.assertEqual(hit["layout"], "window")
        self.assertEqual(hit.get("geom_reason"), "era_border")
        self.assertEqual(other["layout"], "window")
        self.assertEqual(other.get("geom_reason"), "era_border")

    def test_sm_gold_trainer_gold_secret_leftover_is_bleed(self):
        treasure = leftover_ct(119579)
        charger = leftover_ct(129862)
        electropower = leftover_ct(122697)
        if treasure is None or charger is None or electropower is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(
            treasure, "Mysterious Treasure", "Gold Secret Rare | 145/131",
        )
        other = MOD.classify_scan(
            charger, "Electrocharger", "Gold Secret Rare | 193/181",
        )
        ref = MOD.classify_scan(
            electropower, "Electropower", "Gold Secret Rare | 232/214",
        )
        self.assertEqual(hit["layout"], "bleed")
        self.assertTrue(str(hit["source"]).startswith("catalog_bleed"))
        self.assertEqual(hit.get("geom_reason"), "era_border")
        self.assertEqual(other["layout"], "bleed")
        self.assertTrue(str(other["source"]).startswith("catalog_bleed"))
        self.assertEqual(ref["layout"], "bleed")
        self.assertTrue(str(ref["source"]).startswith("catalog_bleed"))

    def test_sm_gold_energy_template_is_not_mega_rules_sheet(self):
        energy = leftover_ct(120578)
        mega = leftover_ct(119311)
        if energy is None or mega is None:
            self.skipTest("leftover replica missing")
        gold = MOD.classify_scan(
            energy, "Fighting Energy", "Gold Secret Rare | 169/145",
        )
        window = MOD.classify_scan(
            mega, "M Charizard ex", "Gold Secret Rare | 108/106",
        )
        self.assertEqual(window["layout"], "window")
        self.assertEqual(window.get("geom_reason"), "gold_rules")
        self.assertGreater(float((gold.get("stats") or {}).get("yellow_border") or 0), 0.40)
        self.assertLess(float((window.get("stats") or {}).get("yellow_border") or 0), 0.40)
        # Gold energy frame still trips gold_rules. A Gold Secret rename
        # would keep window; stamp leftover bleed like Electropower instead.
        self.assertEqual(gold.get("geom_reason"), "gold_rules")
        self.assertEqual(gold["layout"], "window")

    def test_hidden_fates_sv86_is_bleed(self):
        path = leftover("121458_lady-sv86-sv94-hidden-fates.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Lady", "Shiny Rare | SV86/SV94")
        self.assertEqual(hit["layout"], "bleed")

    def test_boundaries_crossed_squirtle_is_window(self):
        path = leftover("111720_squirtle-29-149-boundaries-crossed.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Squirtle", "29/149")
        self.assertEqual(hit["layout"], "window")
        self.assertIn(hit.get("geom_reason"), {"era_border", "rules_panel"})
        self.assertTrue(hit.get("ocr_chrome"))

    def test_mega_evolution_fearow_white_panel_is_window(self):
        path = leftover("351617_fearow.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Fearow", "103/132")
        self.assertEqual(hit["layout"], "window")
        self.assertEqual(hit.get("geom_reason"), "white_rules")

    def test_stellar_crown_squirtle_ir_stays_bleed(self):
        path = leftover("299010_squirtle-illustration-rare-148-142-stellar-crown.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Squirtle", "Illustration Rare | 148/142")
        self.assertEqual(hit["layout"], "bleed")
        self.assertNotEqual(hit.get("geom_reason"), "white_rules")

    def test_cinderace_secret_vmax_stays_bleed(self):
        path = leftover(
            "133167_cinderace-vmax-secret-rare-194-192-rebel-clash.jpg",
        )
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Cinderace VMAX", "Secret Rare | 194/192")
        self.assertEqual(hit["layout"], "bleed")
        self.assertIn(hit.get("geom_reason"), {"no_chrome", "no_art_box"})

    def test_mep_charmander_promo_is_full_art(self):
        path = leftover("380363_charmander.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Charmander", "MEP 038")
        self.assertEqual(hit["layout"], "bleed")
        self.assertIn(hit.get("geom_reason"), {"no_art_box", "no_chrome"})

    def test_quagsire_svp156_type_panel_is_window(self):
        path = leftover("311313_quagsire-cosmos-holo-156-sv-black-star-promos.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Quagsire", "Cosmos Holo | SVP 156")
        self.assertEqual(hit["layout"], "window")
        self.assertEqual(hit.get("geom_reason"), "rules_panel")

    def test_hidden_fates_sv6_charmander_leftover_is_window(self):
        path = leftover("121378_charmander-sv6-sv94-hidden-fates.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Charmander", "Shiny Rare | SV6/SV94")
        self.assertEqual(hit["layout"], "window")
        self.assertEqual(hit.get("geom_reason"), "rules_panel")

    def test_xy_charizard_ex_full_art_is_bleed(self):
        path = leftover("119313_charizard-ex-full-v4.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Charizard EX", "Sheen Holo | Battle Arena Deck 012/106")
        self.assertEqual(hit["layout"], "bleed")
        self.assertNotEqual(hit.get("geom_reason"), "gold_rules")

    def test_chikorita_mep046_illustration_is_bleed(self):
        path = leftover("389929_chikorita.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Chikorita", "MEP 046")
        self.assertEqual(hit["layout"], "bleed")
        self.assertNotEqual(hit.get("geom_reason"), "gold_rules")

    def test_oshawott_mep051_illustration_is_bleed(self):
        path = leftover("389934_oshawott.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Oshawott", "MEP 051")
        self.assertEqual(hit["layout"], "bleed")
        self.assertNotEqual(hit.get("geom_reason"), "name_bar")

    def test_excadrill_ir_is_bleed(self):
        path = leftover(
            "281175_excadrill-illustration-rare-174-162-temporal-forces.jpg",
        )
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Excadrill", "Illustration Rare | 174/162")
        self.assertEqual(hit["layout"], "bleed")

    def test_mega_froslass_ex_full_art_is_bleed(self):
        path = leftover("370903_mega-froslass-ex.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(
            path, "Mega Froslass ex", "Ultra Rare | 265/217",
        )
        self.assertEqual(hit["layout"], "bleed")
        self.assertNotEqual(hit.get("geom_reason"), "art_box")

    def test_accelgor_ir_dark_forest_is_bleed(self):
        path = leftover("342874_accelgor.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Accelgor", "Illustration Rare | 094/086")
        self.assertEqual(hit["layout"], "bleed")

    def test_tepig_ir_autumn_gold_is_bleed(self):
        path = leftover("342876_tepig.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Tepig", "Illustration Rare | 096/086")
        self.assertEqual(hit["layout"], "bleed")

    def test_beautifly_ir_cream_paint_is_bleed(self):
        path = leftover("370857_beautifly.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Beautifly", "Illustration Rare | 219/217")
        self.assertEqual(hit["layout"], "bleed")

    def test_chikorita_104_mp_illustration_is_bleed(self):
        path = leftover("395760_chikorita.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Chikorita", "104/M-P")
        self.assertEqual(hit["layout"], "bleed")

    def test_plasma_freeze_vaporeon_uncommon_is_window(self):
        path = leftover("124960_vaporeon-20-116-plasma-freeze.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Vaporeon", "20/116")
        self.assertEqual(hit["layout"], "window")
        self.assertEqual(hit.get("geom_reason"), "rules_panel")

    def test_tag_team_gx_ultra_rare_leftover_is_bleed(self):
        path = leftover(
            "129840_eevee-snorlax-gx-rare-ultra-171-181-team-up.jpg",
        )
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(
            path, "Eevee & Snorlax GX", "Ultra Rare | 171/181",
        )
        self.assertEqual(hit["layout"], "bleed")

    def test_holo_rare_mega_venusaur_ex_leftover_is_window(self):
        path = leftover("119911_m-venusaur-ex-full-v4.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "M Venusaur ex", "Holo Rare | 002/083")
        self.assertEqual(hit["layout"], "window")

    def test_vaporeon_vmax_prize_pack_leftover_is_bleed(self):
        path = leftover(
            "242241_vaporeon-vmax-030-203-play-pokemon-prize-pack.jpg",
        )
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Vaporeon VMAX", "030/203")
        self.assertEqual(hit["layout"], "bleed")

    def test_mcdonalds_quaxly_019_mp_is_window(self):
        path = leftover("345784_quaxly.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Quaxly", "019/M-P")
        self.assertEqual(hit["layout"], "window")

    def test_quaxly_master_ball_reverse_is_window(self):
        path = leftover("390872_quaxly.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(
            path, "Quaxly", "CSV9C | Master Ball Reverse | 048/208",
        )
        self.assertEqual(hit["layout"], "window")

    def test_cramorant_poke_ball_reverse_is_window(self):
        path = leftover("360216_hop-s-cramorant.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(
            path, "Hop's Cramorant", "Poké Ball Reverse Holo | 143/193",
        )
        self.assertEqual(hit["layout"], "window")

    def test_wobbuffet_svp203_full_art_is_bleed(self):
        path = leftover("331757_team-rocket-s-wobbuffet.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Team Rocket's Wobbuffet", "SVP 203")
        self.assertEqual(hit["layout"], "bleed")

    def test_totodile_mep048_illustration_is_bleed(self):
        path = leftover("389931_totodile.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(path, "Totodile", "MEP 048")
        self.assertEqual(hit["layout"], "bleed")
        self.assertNotEqual(hit.get("geom_reason"), "gold_rules")

    def test_stellar_crown_stamp_blastoise_is_window(self):
        path = leftover("355275_blastoise-ex.jpg")
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(
            path, "Blastoise ex", "Stellar Crown Stamp | 030/142",
        )
        self.assertEqual(hit["layout"], "window")

    def test_dragonite_gx_unified_minds_is_bleed(self):
        path = leftover(
            "131294_dragonite-gx-152-236-unified-minds.jpg",
        )
        if path is None:
            self.skipTest("leftover replica missing")
        hit = MOD.classify_scan(
            path, "Dragonite GX", "Ultra Rare | 152/236",
        )
        self.assertEqual(hit["layout"], "bleed")


    def test_xy_ultra_rare_fa_ex_catalog_is_bleed(self):
        for name, number in (
            ("Pidgeot EX", "Ultra Rare | 104/108"),
            ("Dragonite EX", "Ultra Rare | 106/108"),
            ("Mewtwo EX", "Ultra Rare | 103/108"),
            ("Darkrai EX", "Ultra Rare | 118/122"),
            ("Altaria EX", "Ultra Rare | 123/124"),
            ("Thundurus EX", "Ultra Rare | 98/108"),
        ):
            self.assertEqual(MOD.catalog_layout(name, number), "bleed", msg=f"{name} {number}")
        # Mid-set Ultra Rare EX stays a framed window.
        self.assertEqual(
            MOD.catalog_layout("Mega Eelektross ex", "Ultra Rare | 061/217"),
            "window",
        )

    def test_xy_ultra_rare_fa_ex_leftovers_are_bleed(self):
        cases = (
            (118500, "Pidgeot EX", "Ultra Rare | 104/108"),
            (118502, "Dragonite EX", "Ultra Rare | 106/108"),
            (118499, "Mewtwo EX", "Ultra Rare | 103/108"),
            (110590, "Darkrai EX", "Ultra Rare | 118/122"),
            (119092, "Altaria EX", "Ultra Rare | 123/124"),
            (126712, "Thundurus EX", "Ultra Rare | 98/108"),
        )
        for ct, name, number in cases:
            path = leftover_ct(ct)
            if path is None:
                self.skipTest(f"leftover {ct} missing")
            hit = MOD.classify_scan(path, name, number)
            self.assertEqual(hit["layout"], "bleed", msg=f"{name} {hit}")


class CtIdSelection(unittest.TestCase):
    def groups(self) -> dict[str, list[dict]]:
        return {
            "v1": [{"ct_id": 10}, {"ct_id": 11}],
            "v2": [{"ct_id": "20"}],
            "v3": [{"ct_id": 30, "card_id": 60}],
        }

    def test_empty_id_set_selects_nothing(self):
        self.assertEqual(MOD.select_groups_by_ct_ids(self.groups(), set()), {})

    def test_no_id_option_runs_every_group(self):
        self.assertEqual(MOD.ct_id_action(False, set()), "all")
        self.assertEqual(MOD.ct_id_action(False, {10}), "all")

    def test_id_option_without_ids_classifies_nothing(self):
        self.assertEqual(MOD.ct_id_action(True, set()), "none")
        self.assertEqual(MOD.ct_id_action(True, {10}), "select")

    def test_ids_in_two_groups_select_only_those_groups(self):
        picked = MOD.select_groups_by_ct_ids(self.groups(), {11, 20})
        self.assertEqual(set(picked), {"v1", "v2"})
        self.assertEqual(picked["v1"], [{"ct_id": 10}, {"ct_id": 11}])

    def test_id_in_no_group_selects_nothing(self):
        self.assertEqual(MOD.select_groups_by_ct_ids(self.groups(), {999}), {})

    def test_command_line_tokens_stay_strict(self):
        self.assertEqual(MOD.parse_ct_ids(["10, 11", "20"]), {10, 11, 20})
        self.assertEqual(MOD.parse_ct_ids(["12,,13"]), {12, 13})
        self.assertEqual(MOD.parse_ct_ids([]), set())
        with self.assertRaises(ValueError):
            MOD.parse_ct_ids(["12,x"])

    def test_id_file_skips_blank_lines_and_comments(self):
        text = "# nightly 2026-12-02\n\n12 # note\n  13  \n"
        self.assertEqual(MOD.parse_ct_ids(MOD.parse_ct_id_lines(text)), {12, 13})
        self.assertEqual(MOD.parse_ct_id_lines("# only a comment\n\n"), [])


class CtIdMainWiring(unittest.TestCase):
    GROUPS = {
        "v1": [{"ct_id": 10, "version": "v1"}],
        "v2": [{"ct_id": 11, "version": "v2"}],
    }

    def run_main(self, argv: list[str], groups: dict[str, list[dict]] | None = None):
        """Run main() with the database and the classifier patched out, in a scratch cwd
        so the dry-run proposals file cannot land in the checkout."""
        loaded: list[dict] = []
        classified: list[list[str]] = []

        def fake_load_groups(**kwargs):
            loaded.append(kwargs)
            source = groups if groups is not None else self.GROUPS
            return {key: [dict(m) for m in members] for key, members in source.items()}

        def fake_classify(selected, *args, **kwargs):
            classified.append(sorted(selected))
            return [], []

        stdout = io.StringIO()
        cwd = os.getcwd()
        patched = {
            "load_ocr_rows": lambda *a, **k: {},
            "load_groups": fake_load_groups,
            "index_leftovers": lambda *a, **k: {},
            "classify_groups": fake_classify,
        }
        originals = {name: getattr(MOD, name) for name in patched}
        with tempfile.TemporaryDirectory() as tmp:
            os.chdir(tmp)
            sys.argv = ["artwork-layout.py"] + argv
            for name, value in patched.items():
                setattr(MOD, name, value)
            try:
                with contextlib.redirect_stdout(stdout):
                    code = MOD.main()
            finally:
                for name, value in originals.items():
                    setattr(MOD, name, value)
                sys.argv = ["artwork-layout.test.py"]
                os.chdir(cwd)
        return code, stdout.getvalue(), loaded, classified

    def assert_classifies_nothing(self, argv: list[str]) -> None:
        code, text, loaded, classified = self.run_main(argv)
        self.assertEqual(code, 0, text)
        self.assertIn("no ct ids given: nothing to classify", text)
        self.assertEqual(loaded, [])
        self.assertEqual(classified, [])
        self.assertFalse(Path("scripts/out/artwork-repair-proposals.csv").exists())

    def test_empty_ct_ids_option_classifies_no_group(self):
        self.assert_classifies_nothing(["--ct-ids", ""])

    def test_blank_ct_ids_option_classifies_no_group(self):
        self.assert_classifies_nothing(["--ct-ids", " , "])

    def test_empty_ct_id_file_classifies_no_group(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "ct-ids.txt"
            path.write_text("")
            self.assert_classifies_nothing(["--ct-id-file", str(path)])

    def test_comment_only_ct_id_file_classifies_no_group(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "ct-ids.txt"
            path.write_text("# nightly 2026-12-02\n\n")
            self.assert_classifies_nothing(["--ct-id-file", str(path)])

    def test_ids_from_file_and_option_are_unioned(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "ct-ids.txt"
            path.write_text("11 # from the file\n")
            code, _text, _loaded, classified = self.run_main(
                ["--ct-ids", "10", "--ct-id-file", str(path)]
            )
        self.assertEqual(code, 0)
        self.assertEqual(classified, [["v1", "v2"]])

    def test_selected_ids_are_classified_and_strays_are_reported(self):
        code, text, _loaded, classified = self.run_main(["--ct-ids", "11,999"])
        self.assertEqual(code, 0)
        self.assertEqual(classified, [["v2"]])
        self.assertIn("no version group for ct_ids: 999", text)
        self.assertNotIn("after --version filter", text)

    def test_stray_id_report_mentions_the_version_filter(self):
        code, text, _loaded, classified = self.run_main(
            ["--version", "v1", "--ct-ids", "11"], groups={"v1": [{"ct_id": 10}]}
        )
        self.assertEqual(code, 0)
        self.assertEqual(classified, [[]])
        self.assertIn(
            "no version group (after --version filter) for ct_ids: 11", text
        )

    def test_no_id_option_classifies_every_group(self):
        code, text, loaded, classified = self.run_main([])
        self.assertEqual(code, 0)
        self.assertEqual(classified, [["v1", "v2"]])
        self.assertNotIn("no ct ids given", text)
        self.assertEqual(loaded, [{"limit": 0, "versions": None}])


WRITER_KEY = "MARKETPLACE_WRITER_DATABASE_URL"
FAKE_URL = "postgresql://fakeuser:fakepass@fakehost:5432/fakedb"
IDENTITY_MARKER = "pg_has_role"

# The container psql path prints NULL as empty text; the writer path must
# build the same groups from tuples whose NULLs are None.
CONTAINER_TEXT = (
    "v1\t10\t20\tPikachu\t1/100\tCommon\t\tBase Set\n"
    "v1\t11\t21\t\t2/100\tRare\tjapanese\t\n"
)
WRITER_ROWS = (
    ("v1", 10, 20, "Pikachu", "1/100", "Common", None, "Base Set"),
    ("v1", 11, 21, None, "2/100", "Rare", "japanese", None),
)
EXPECTED_GROUPS = {
    "v1": [
        {
            "version": "v1",
            "ct_id": 10,
            "card_id": 20,
            "name": "Pikachu",
            "number": "1/100",
            "rarity": "Common",
            "nationality": "",
            "set_name": "Base Set",
        },
        {
            "version": "v1",
            "ct_id": 11,
            "card_id": 21,
            "name": "",
            "number": "2/100",
            "rarity": "Rare",
            "nationality": "japanese",
            "set_name": "",
        },
    ]
}


class FailSubprocess:
    """Any subprocess.run call (docker, psql) fails the test."""

    def run(self, *args, **kwargs):
        raise AssertionError("subprocess.run must not run on the --writer-url path")


class FailTempfile:
    """Any temp file (docker csv staging) fails the test."""

    def NamedTemporaryFile(self, *args, **kwargs):
        raise AssertionError("the --writer-url apply path must not write files")


class FakeCursor:
    def __init__(self, conn):
        self.conn = conn

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False

    def execute(self, sql, params=None):
        self.conn.execute(sql, params)

    def fetchall(self):
        return list(self.conn.rows)

    def fetchone(self):
        return self.conn.fetchone_row


class FakeConn:
    def __init__(
        self,
        rows=(),
        fail_on=(),
        error_text="",
        error_instance=None,
        identity_row=("pokoin_marketplace", False),
        identity_error="",
        rollback_raises=False,
    ):
        self.rows = rows
        self.fail_on = set(fail_on)
        self.error_text = error_text
        self.error_instance = error_instance
        self.identity_row = identity_row
        self.identity_error = identity_error
        self.rollback_raises = rollback_raises
        # calls holds the data statements only; executed holds every statement,
        # the identity check included, so the identity never disturbs call counts.
        self.calls = []
        self.executed = []
        self.fetchone_row = None
        self.commits = 0
        self.rollbacks = 0
        self.closed = False

    def cursor(self):
        return FakeCursor(self)

    def execute(self, sql, params=None):
        self.executed.append((sql, params))
        if IDENTITY_MARKER in sql:
            if self.identity_error:
                raise RuntimeError(self.identity_error)
            self.fetchone_row = self.identity_row
            return
        self.calls.append((sql, params))
        if self.error_instance is not None:
            raise self.error_instance
        if len(self.calls) in self.fail_on:
            raise RuntimeError(self.error_text or "fake statement failure")

    def fetchone(self):
        return self.fetchone_row

    def commit(self):
        self.commits += 1

    def rollback(self):
        self.rollbacks += 1
        if self.rollback_raises:
            raise RuntimeError("connection is gone")

    def close(self):
        self.closed = True


class FakePsycopg(types.ModuleType):
    def __init__(self):
        super().__init__("psycopg")
        self.urls = []
        self.conns = []
        self.rows = ()
        self.fail_on = ()
        self.statement_error = ""
        self.connect_error = ""
        self.error_instance = None
        self.identity_row = ("pokoin_marketplace", False)
        self.identity_error = ""
        self.rollback_raises = False

    def connect(self, url):
        self.urls.append(url)
        if self.connect_error:
            raise RuntimeError(self.connect_error)
        conn = FakeConn(
            rows=self.rows,
            fail_on=self.fail_on,
            error_text=self.statement_error,
            error_instance=self.error_instance,
            identity_row=self.identity_row,
            identity_error=self.identity_error,
            rollback_raises=self.rollback_raises,
        )
        self.conns.append(conn)
        return conn


class FakeDiagError(Exception):
    """Stand-in for a psycopg error carrying diag.message_primary."""

    def __init__(self, primary):
        super().__init__(primary)
        self.diag = types.SimpleNamespace(message_primary=primary)


class WriterUrl(unittest.TestCase):
    def set_writer(self, url, psycopg_mod):
        """Point the module at the fake writer URL; restore on pass or failure."""
        old_url, old_psy = MOD._WRITER_URL, MOD._PSYCOPG
        MOD._WRITER_URL = url
        MOD._PSYCOPG = psycopg_mod
        self.addCleanup(setattr, MOD, "_WRITER_URL", old_url)
        self.addCleanup(setattr, MOD, "_PSYCOPG", old_psy)

    def env_with(self, key_value):
        env = {
            name: value for name, value in os.environ.items() if name != WRITER_KEY
        }
        if key_value is not None:
            env[WRITER_KEY] = key_value
        return env

    def run_main_missing_writer_env(self, key_value):
        """main() with --writer-url and a missing/blank variable; nothing may run."""
        called = []

        def recorder(name):
            def fn(*args, **kwargs):
                called.append(name)
                return {}

            return fn

        patched = {
            "load_ocr_rows": recorder("load_ocr_rows"),
            "load_groups": recorder("load_groups"),
            "load_no_chrome_groups": recorder("load_no_chrome_groups"),
            "index_leftovers": recorder("index_leftovers"),
            "classify_groups": recorder("classify_groups"),
            "classify_each_leftover": recorder("classify_each_leftover"),
        }
        stderr = io.StringIO()
        stdout = io.StringIO()
        code = None
        with contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.dict(os.environ, self.env_with(key_value), clear=True))
            stack.enter_context(
                mock.patch.object(sys, "argv", ["artwork-layout.py", "--writer-url"])
            )
            stack.enter_context(mock.patch.object(sys, "stderr", stderr))
            stack.enter_context(mock.patch.object(sys, "stdout", stdout))
            for name, value in patched.items():
                stack.enter_context(mock.patch.object(MOD, name, value))
            code = MOD.main()
        return code, stderr.getvalue(), stdout.getvalue(), called

    def test_missing_writer_env_stops_before_anything_runs(self):
        code, err, _out, called = self.run_main_missing_writer_env(None)
        self.assertNotEqual(code, 0)
        self.assertIn(WRITER_KEY, err)
        self.assertEqual(called, [])
        self.assertEqual(MOD._WRITER_URL, None)

    def test_blank_writer_env_stops_before_anything_runs(self):
        code, err, _out, called = self.run_main_missing_writer_env("   ")
        self.assertNotEqual(code, 0)
        self.assertIn(WRITER_KEY, err)
        self.assertEqual(called, [])
        self.assertEqual(MOD._WRITER_URL, None)

    def test_main_reads_through_the_fake_psycopg_and_never_docker(self):
        fake = FakePsycopg()
        fake.rows = WRITER_ROWS
        # main() assigns the module globals itself; restore them after the test.
        self.set_writer(None, None)
        captured = []

        def fake_classify(groups, *args, **kwargs):
            captured.append(groups)
            return [], []

        stdout = io.StringIO()
        cwd = os.getcwd()
        with tempfile.TemporaryDirectory() as tmp:
            os.chdir(tmp)
            try:
                with contextlib.ExitStack() as stack:
                    stack.enter_context(
                        mock.patch.dict(os.environ, self.env_with(FAKE_URL), clear=True)
                    )
                    stack.enter_context(mock.patch.dict(sys.modules, {"psycopg": fake}))
                    stack.enter_context(
                        mock.patch.object(
                            sys, "argv", ["artwork-layout.py", "--writer-url"]
                        )
                    )
                    stack.enter_context(mock.patch.object(sys, "stdout", stdout))
                    stack.enter_context(
                        mock.patch.object(MOD, "subprocess", FailSubprocess())
                    )
                    stack.enter_context(
                        mock.patch.object(MOD, "load_ocr_rows", lambda *a, **k: {})
                    )
                    stack.enter_context(
                        mock.patch.object(MOD, "index_leftovers", lambda *a, **k: {})
                    )
                    stack.enter_context(
                        mock.patch.object(MOD, "classify_groups", fake_classify)
                    )
                    code = MOD.main()
            finally:
                os.chdir(cwd)
        self.assertEqual(code, 0)
        self.assertEqual(fake.urls, [FAKE_URL])
        self.assertEqual(len(fake.conns), 1)
        conn = fake.conns[0]
        self.assertTrue(conn.closed)
        self.assertEqual(len(conn.calls), 1)
        self.assertIn("marketplace_search_candidates", conn.calls[0][0])
        self.assertEqual(captured[0], EXPECTED_GROUPS)

    def test_writer_groups_match_the_container_tab_text(self):
        def fake_psql(sql):
            return CONTAINER_TEXT

        with mock.patch.object(MOD, "psql", fake_psql):
            container_groups = MOD.load_groups()
            container_no_chrome = MOD.load_no_chrome_groups()
        self.assertEqual(container_groups, EXPECTED_GROUPS)
        self.assertEqual(container_no_chrome, EXPECTED_GROUPS)

        fake = FakePsycopg()
        fake.rows = WRITER_ROWS
        self.set_writer(FAKE_URL, fake)
        with mock.patch.object(MOD, "subprocess", FailSubprocess()):
            writer_groups = MOD.load_groups()
            writer_no_chrome = MOD.load_no_chrome_groups()
        self.assertEqual(writer_groups, EXPECTED_GROUPS)
        self.assertEqual(writer_no_chrome, EXPECTED_GROUPS)
        self.assertEqual(fake.urls, [FAKE_URL, FAKE_URL])
        for conn in fake.conns:
            self.assertTrue(conn.closed)

    def test_apply_rows_runs_the_three_statements_in_one_commit(self):
        fake = FakePsycopg()
        self.set_writer(FAKE_URL, fake)
        with mock.patch.object(MOD, "tempfile", FailTempfile()), \
                mock.patch.object(MOD, "subprocess", FailSubprocess()):
            MOD.apply_rows(
                [("v1", "bleed", "catalog_unanimous"), ("v2", "window", "mixed_majority")],
                [
                    (10, "window", "agree:no_chrome", "v1"),
                    (11, "bleed", "catalog_missing_scan", "v2"),
                ],
            )
        self.assertEqual(fake.urls, [FAKE_URL])
        self.assertEqual(len(fake.conns), 1)
        conn = fake.conns[0]
        self.assertEqual(len(conn.calls), 3)
        sqls = [sql for sql, _params in conn.calls]
        self.assertIn("update public.pokoin_version_sets", sqls[0])
        self.assertIn("art_layout_source", sqls[0])
        self.assertIn("updated_at = now()", sqls[0])
        self.assertIn("manual:", sqls[0])
        self.assertIn("insert into public.marketplace_leftover_art_layouts", sqls[1])
        self.assertIn("on conflict (ct_id) do update", sqls[1])
        self.assertIn("manual:", sqls[1])
        self.assertIn("update public.marketplace_search_candidates", sqls[2])
        self.assertEqual(
            conn.calls[0][1],
            (["v1", "v2"], ["bleed", "window"], ["catalog_unanimous", "mixed_majority"]),
        )
        self.assertEqual(
            conn.calls[1][1],
            (
                [10, 11],
                ["window", "bleed"],
                ["agree:no_chrome", "catalog_missing_scan"],
                ["v1", "v2"],
            ),
        )
        self.assertEqual(conn.calls[2][1], (["v1", "v2"], [10, 11]))
        self.assertEqual(conn.commits, 1)
        self.assertEqual(conn.rollbacks, 0)
        self.assertTrue(conn.closed)
        for sql in sqls:
            self.assertNotIn("create temp table", sql)
            self.assertNotIn("\\copy", sql)

    def test_second_statement_error_rolls_back_without_commit(self):
        fake = FakePsycopg()
        fake.fail_on = {2}
        fake.statement_error = "fake failure on statement two"
        self.set_writer(FAKE_URL, fake)
        stderr = io.StringIO()
        with mock.patch.object(sys, "stderr", stderr):
            with self.assertRaises(SystemExit) as caught:
                MOD.apply_rows([("v1", "bleed", "catalog")], [(10, "window", "src", "v1")])
        self.assertEqual(caught.exception.code, 2)
        conn = fake.conns[0]
        self.assertEqual(len(conn.calls), 2)
        self.assertEqual(conn.rollbacks, 1)
        self.assertEqual(conn.commits, 0)
        self.assertTrue(conn.closed)
        lines = [line for line in stderr.getvalue().splitlines() if line.strip()]
        self.assertEqual(len(lines), 1)

    def test_both_row_lists_empty_write_nothing(self):
        fake = FakePsycopg()
        self.set_writer(FAKE_URL, fake)
        MOD.apply_rows([], [])
        self.assertEqual(fake.urls, [])
        self.assertEqual(fake.conns, [])

    def test_connect_error_never_prints_the_url_user_or_password(self):
        fake = FakePsycopg()
        fake.connect_error = (
            "connection to server at fakehost failed: password authentication failed "
            f"for user fakeuser with password fakepass: {FAKE_URL}"
        )
        self.set_writer(FAKE_URL, fake)
        stdout = io.StringIO()
        stderr = io.StringIO()
        with mock.patch.object(sys, "stdout", stdout), \
                mock.patch.object(sys, "stderr", stderr):
            with self.assertRaises(SystemExit):
                MOD.apply_rows([("v1", "bleed", "catalog")], [])
        printed = stdout.getvalue() + stderr.getvalue()
        for secret in (FAKE_URL, "fakeuser", "fakepass", "fakehost"):
            self.assertNotIn(secret, printed)
        self.assertTrue(printed.strip())

    def test_load_error_never_prints_the_url_user_or_password(self):
        fake = FakePsycopg()
        fake.connect_error = (
            f"server at fakehost refused user fakeuser password fakepass: {FAKE_URL}"
        )
        self.set_writer(FAKE_URL, fake)
        stdout = io.StringIO()
        stderr = io.StringIO()
        with mock.patch.object(sys, "stdout", stdout), \
                mock.patch.object(sys, "stderr", stderr):
            with self.assertRaises(SystemExit):
                MOD.load_groups()
        printed = stdout.getvalue() + stderr.getvalue()
        for secret in (FAKE_URL, "fakeuser", "fakepass", "fakehost"):
            self.assertNotIn(secret, printed)
        self.assertTrue(printed.strip())

    def test_without_the_flag_psql_is_still_the_database_function(self):
        self.assertIsNone(MOD._WRITER_URL)
        calls = []

        def fake_psql(sql):
            calls.append(sql)
            return CONTAINER_TEXT

        with mock.patch.object(MOD, "psql", fake_psql), \
                mock.patch.object(MOD, "subprocess", FailSubprocess()):
            groups = MOD.load_groups()
        self.assertEqual(len(calls), 1)
        self.assertIn("marketplace_search_candidates", calls[0])
        self.assertEqual(groups, EXPECTED_GROUPS)

    def assert_no_secrets_printed(self, caught, stdout_text, stderr_text):
        exc = caught.exception
        tb = "".join(
            traceback.format_exception(type(exc), exc, exc.__traceback__)
        )
        for secret in (FAKE_URL, "fakeuser", "fakepass", "fakehost"):
            self.assertNotIn(secret, stdout_text)
            self.assertNotIn(secret, stderr_text)
            self.assertNotIn(secret, tb)

    def test_identity_answers_other_than_false_stop_before_any_read(self):
        for identity_row, role in (
            (("pokoin_marketplace", True), "pokoin_marketplace"),
            (("postgres", None), "postgres"),
            (None, None),
        ):
            with self.subTest(identity_row=identity_row):
                fake = FakePsycopg()
                fake.identity_row = identity_row
                self.set_writer(FAKE_URL, fake)
                stderr = io.StringIO()
                with mock.patch.object(sys, "stderr", stderr):
                    with self.assertRaises(SystemExit) as caught:
                        MOD.load_groups()
                self.assertEqual(caught.exception.code, 2)
                text = stderr.getvalue()
                self.assertIn("limited role", text)
                if role:
                    self.assertIn(role, text)
                conn = fake.conns[0]
                # Only the identity statement ran; no loader statement did.
                self.assertEqual(len(conn.executed), 1)
                self.assertIn(IDENTITY_MARKER, conn.executed[0][0])
                self.assertEqual(conn.calls, [])
                self.assertTrue(conn.closed)

    def test_identity_error_stops_before_any_read_and_prints_no_secrets(self):
        fake = FakePsycopg()
        fake.identity_error = (
            f"permission denied at fakehost for fakeuser:fakepass: {FAKE_URL}"
        )
        self.set_writer(FAKE_URL, fake)
        stdout = io.StringIO()
        stderr = io.StringIO()
        with mock.patch.object(sys, "stdout", stdout), \
                mock.patch.object(sys, "stderr", stderr):
            with self.assertRaises(SystemExit) as caught:
                MOD.load_groups()
        self.assertEqual(caught.exception.code, 2)
        text = stderr.getvalue()
        self.assertIn("limited role", text)
        self.assertIn("identity check failed", text)
        self.assert_no_secrets_printed(caught, stdout.getvalue(), text)
        conn = fake.conns[0]
        self.assertEqual(len(conn.executed), 1)
        self.assertEqual(conn.calls, [])

    def test_identity_check_holds_with_apply_too(self):
        fake = FakePsycopg()
        fake.identity_row = ("pokoin_marketplace", True)
        self.set_writer(FAKE_URL, fake)
        stderr = io.StringIO()
        with mock.patch.object(sys, "stderr", stderr):
            with self.assertRaises(SystemExit) as caught:
                MOD.apply_rows([("v1", "bleed", "catalog")], [(10, "window", "src", "v1")])
        self.assertEqual(caught.exception.code, 2)
        text = stderr.getvalue()
        self.assertIn("limited role", text)
        self.assertIn("pokoin_marketplace", text)
        conn = fake.conns[0]
        self.assertEqual(len(conn.executed), 1)
        self.assertEqual(conn.calls, [])
        self.assertEqual(conn.commits, 0)
        self.assertTrue(conn.closed)

    def test_identity_false_goes_on(self):
        fake = FakePsycopg()
        fake.rows = WRITER_ROWS
        self.set_writer(FAKE_URL, fake)
        groups = MOD.load_groups()
        self.assertEqual(groups, EXPECTED_GROUPS)
        conn = fake.conns[0]
        self.assertEqual(len(conn.executed), 2)
        self.assertIn(IDENTITY_MARKER, conn.executed[0][0])
        self.assertEqual(len(conn.calls), 1)

    def test_full_apply_run_records_no_child_process(self):
        fake = FakePsycopg()
        fake.rows = WRITER_ROWS
        # main() assigns the module globals itself; restore them after the test.
        self.set_writer(None, None)
        recorded = []

        class RecordingSubprocess:
            def run(self, *args, **kwargs):
                recorded.append(("run", args))

            def Popen(self, *args, **kwargs):
                recorded.append(("Popen", args))

        def fake_classify(groups, *args, **kwargs):
            return (
                [("v1", "bleed", "catalog_unanimous")],
                [(10, "window", "agree:no_chrome", "v1")],
            )

        stdout = io.StringIO()
        stderr = io.StringIO()
        cwd = os.getcwd()
        with tempfile.TemporaryDirectory() as tmp:
            os.chdir(tmp)
            try:
                with contextlib.ExitStack() as stack:
                    stack.enter_context(
                        mock.patch.dict(os.environ, self.env_with(FAKE_URL), clear=True)
                    )
                    stack.enter_context(mock.patch.dict(sys.modules, {"psycopg": fake}))
                    stack.enter_context(
                        mock.patch.object(
                            sys, "argv", ["artwork-layout.py", "--writer-url", "--apply"]
                        )
                    )
                    stack.enter_context(mock.patch.object(sys, "stdout", stdout))
                    stack.enter_context(mock.patch.object(sys, "stderr", stderr))
                    stack.enter_context(
                        mock.patch.object(MOD, "subprocess", RecordingSubprocess())
                    )
                    stack.enter_context(
                        mock.patch.object(MOD, "load_ocr_rows", lambda *a, **k: {})
                    )
                    stack.enter_context(
                        mock.patch.object(MOD, "index_leftovers", lambda *a, **k: {})
                    )
                    stack.enter_context(
                        mock.patch.object(MOD, "classify_groups", fake_classify)
                    )
                    code = MOD.main()
            finally:
                os.chdir(cwd)
        self.assertEqual(code, 0)
        self.assertEqual(recorded, [])
        self.assertEqual(fake.urls, [FAKE_URL, FAKE_URL])
        load_conn, apply_conn = fake.conns
        self.assertEqual(load_conn.commits, 0)
        self.assertEqual(apply_conn.commits, 1)
        self.assertEqual(len(apply_conn.executed), 4)
        self.assertEqual(len(apply_conn.calls), 3)
        self.assertTrue(apply_conn.closed)
        self.assertTrue(load_conn.closed)
        printed = stdout.getvalue() + stderr.getvalue()
        for secret in (FAKE_URL, "fakeuser", "fakepass", "fakehost"):
            self.assertNotIn(secret, printed)

    def test_statement_error_with_secrets_reaches_nothing(self):
        secret_text = f"server at fakehost rejected fakeuser:fakepass for {FAKE_URL}"
        for label, exc in (
            ("RuntimeError", RuntimeError(secret_text)),
            ("FakeDiagError", FakeDiagError(secret_text)),
        ):
            with self.subTest(label=label):
                fake = FakePsycopg()
                fake.error_instance = exc
                self.set_writer(FAKE_URL, fake)
                stdout = io.StringIO()
                stderr = io.StringIO()
                with mock.patch.object(sys, "stdout", stdout), \
                        mock.patch.object(sys, "stderr", stderr):
                    with self.assertRaises(SystemExit) as caught:
                        MOD.apply_rows([("v1", "bleed", "catalog")], [])
                self.assertEqual(caught.exception.code, 2)
                text = stderr.getvalue()
                self.assertIn(label, text)
                self.assert_no_secrets_printed(caught, stdout.getvalue(), text)

    def test_connect_error_with_secrets_reaches_nothing(self):
        fake = FakePsycopg()
        fake.connect_error = (
            f"could not connect fakeuser:fakepass@fakehost: {FAKE_URL}"
        )
        self.set_writer(FAKE_URL, fake)
        stdout = io.StringIO()
        stderr = io.StringIO()
        with mock.patch.object(sys, "stdout", stdout), \
                mock.patch.object(sys, "stderr", stderr):
            with self.assertRaises(SystemExit) as caught:
                MOD.load_groups()
        self.assertEqual(caught.exception.code, 2)
        self.assertIn("RuntimeError", stderr.getvalue())
        self.assert_no_secrets_printed(caught, stdout.getvalue(), stderr.getvalue())

    def test_statement_error_prints_the_server_primary_message(self):
        fake = FakePsycopg()
        fake.error_instance = FakeDiagError(
            "permission denied for table pokoin_version_sets"
        )
        self.set_writer(FAKE_URL, fake)
        stderr = io.StringIO()
        with mock.patch.object(sys, "stderr", stderr):
            with self.assertRaises(SystemExit) as caught:
                MOD.apply_rows([("v1", "bleed", "catalog")], [])
        self.assertEqual(caught.exception.code, 2)
        text = stderr.getvalue()
        self.assertIn("FakeDiagError", text)
        self.assertIn("permission denied for table pokoin_version_sets", text)

    def test_null_version_becomes_empty_text_in_writer_groups(self):
        container_text = "\t10\t20\tPikachu\t1/100\tCommon\t\tBase Set\n"

        def fake_psql(sql):
            return container_text

        with mock.patch.object(MOD, "psql", fake_psql):
            container_groups = MOD.load_groups()
        fake = FakePsycopg()
        fake.rows = ((None, 10, 20, "Pikachu", "1/100", "Common", None, "Base Set"),)
        self.set_writer(FAKE_URL, fake)
        writer_groups = MOD.load_groups()
        self.assertEqual(container_groups, writer_groups)
        self.assertIn("", writer_groups)
        self.assertEqual(writer_groups[""][0]["version"], "")
        self.assertEqual(container_groups[""][0]["version"], "")

    def test_rollback_that_raises_still_ends_with_the_line_and_exit(self):
        fake = FakePsycopg()
        fake.fail_on = {1}
        fake.statement_error = "statement one failed"
        fake.rollback_raises = True
        self.set_writer(FAKE_URL, fake)
        stderr = io.StringIO()
        with mock.patch.object(sys, "stderr", stderr):
            with self.assertRaises(SystemExit) as caught:
                MOD.apply_rows([("v1", "bleed", "catalog")], [])
        self.assertEqual(caught.exception.code, 2)
        text = stderr.getvalue()
        lines = [line for line in text.splitlines() if line.strip()]
        self.assertEqual(len(lines), 1)
        self.assertIn("apply failed", text)
        conn = fake.conns[0]
        self.assertEqual(conn.rollbacks, 1)
        self.assertEqual(conn.commits, 0)
        self.assertTrue(conn.closed)

    def test_read_failure_ends_with_the_line_and_exit(self):
        fake = FakePsycopg()
        fake.error_instance = RuntimeError(
            f"select failed at fakehost for fakeuser:fakepass: {FAKE_URL}"
        )
        self.set_writer(FAKE_URL, fake)
        stdout = io.StringIO()
        stderr = io.StringIO()
        with mock.patch.object(sys, "stdout", stdout), \
                mock.patch.object(sys, "stderr", stderr):
            with self.assertRaises(SystemExit) as caught:
                MOD.load_groups()
        self.assertEqual(caught.exception.code, 2)
        text = stderr.getvalue()
        lines = [line for line in text.splitlines() if line.strip()]
        self.assertEqual(len(lines), 1)
        self.assertIn("read failed", text)
        self.assertIn("RuntimeError", text)
        self.assert_no_secrets_printed(caught, stdout.getvalue(), text)
        conn = fake.conns[0]
        self.assertEqual(conn.rollbacks, 1)
        self.assertTrue(conn.closed)


if __name__ == "__main__":
    unittest.main()
