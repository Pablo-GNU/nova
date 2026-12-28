# Printable ESP32 terminal case

A PLA case for the Freenove FNK0104N voice terminal, with a forward-facing speaker, folding desk leg and wall mounts. **Fit has only been checked digitally; a physical print must confirm it.**

![Case, front view](images/front.png)

| Piece | Purpose |
|---|---|
| `front.stl` | Screen frame and board mounting |
| `speaker-chin.stl` | Separate speaker pocket and grille |
| `back.stl` | Rear cover, wall keyholes and battery bay |
| `leg.stl` | Folding desk stand |
| `boot-button.stl` | Captive BOOT plunger |
| `fit-test.stl` | Test plate; print this first |

[Back and open leg](images/back.png) · [Centre section (x=0)](images/section.png) · [Exploded view](images/exploded.png)

## Hardware

- Four M3 × 6 mm self-tapping screws into PLA for the board; four M3 × 10 mm for the back; two M3 × 16 mm for the leg pivots. Heads must be no more than 5.5 mm in diameter.
- Thin 0.5–1 mm foam for the speaker posts; an optional foam ring for the microphone; double-sided tape for an optional battery.
- For wall mounting, two screws 40 mm apart horizontally: heads up to 8 mm diameter and 2.4 mm thick, shanks up to 4 mm diameter. Choose suitable wall anchors.

## Print and fit

On an Ender 3 Pro with PLA: 0.2 mm layers, 0.4 mm nozzle, four walls, 20–25% infill, no supports. The STLs in `stl/` are already oriented; use a brim only if a corner lifts.

**Print `fit-test.stl` first.** Check the board holes, screen window and microphone alignment, and fit the speaker with its cable in the pocket and side groove. Adjust before printing the full case.

## Assembly

1. Insert the speaker chin into the front from inside. Place the speaker in the chin, routing its cable through the groove on the right as seen from the front.
2. Secure the board with four M3 × 6 screws and connect the speaker cable to **SPEAKER**. Add foam to the back's speaker posts.
3. Attach the leg to the back with its two M3 × 16 pivots. Insert the BOOT button from inside the back.
4. Plug in USB and lead its cable through the bottom notch. Close the back with four M3 × 10 screws. Do not overtighten.

An optional protected 3.7 V LiPo up to 60 × 50 × 8 mm fits the bay. Before connecting it, check the connector polarity against the board's **+** and **−** marks. Secure it with double-sided tape, keep it away from screws, and never puncture it. Keep the antenna area clear.

The straight USB plug's rigid body can be up to 24.5 mm long on the desk, or 35 mm on the wall; check your cable's bend and routing too.

## Adjust and regenerate

In `nova-case.scad`, `speaker=[length,width,thickness]` changes the chin and matching front opening. Supported dimensions are 38–40 mm long, 26–28 mm wide and 8–14 mm thick; these conservative limits leave room for the fixed bosses, posts and grille. `clearance` adjusts the pocket (0.3–0.5 mm per side), and `stem_start` adjusts the BOOT button. The switch height is undocumented: verify that the button does not press it at rest and adjust the stem as needed.

The plug body limit of 13 × 7.8 mm and battery bay of 60 × 50 × 8 mm are fixed design limits, not parameters. `check.py` checks the default sizes only; its mock is deliberately independent of the SCAD parameters. Print the fit test and verify any adjusted design physically.

The committed STLs are binary; OpenSCAD 2021.01 writes ASCII STL, which is equally printable.

From the repository root, regenerate each print-oriented STL with OpenSCAD, then run the checker with Python packages `numpy`, `trimesh`, `manifold3d`, `shapely` and `scipy` installed:

```sh
for part in front speaker-chin back leg boot-button fit-test; do
  openscad -D "part=\"$part\"" -o "hardware/esp32-case/stl/$part.stl" hardware/esp32-case/nova-case.scad
done
python hardware/esp32-case/check.py
```

Dimensions are based on the LCDWIKI ES3C35P drawing, compared with Freenove's FNK0104N photos. Digital checks are not a substitute for confirming the printed fit.
