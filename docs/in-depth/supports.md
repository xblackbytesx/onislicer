# Supports and rafts

In **Prepare**, **Supports** places them for you and **Edit supports** lets you do it by
hand. After you change a setting, choose **Regenerate** to apply it.

## Preset and density

The preset sets the sizes of a support, and the density sets how close together they stand.
They are separate choices: many light supports or a few heavy ones can both be right.

| Preset | Tip | Pillar | Base | Tip depth |
|---|---|---|---|---|
| **Light** | 0.20 mm | 0.80 mm | 2.0 mm | 0.15 mm |
| **Medium** | 0.30 mm | 1.20 mm | 3.0 mm | 0.20 mm |
| **Heavy** | 0.50 mm | 1.80 mm | 4.4 mm | 0.30 mm |

| Density | Supports on a flat underside |
|---|---|
| **Sparse** | 4.5 mm apart |
| **Normal** | 3 mm apart |
| **Dense** | 2 mm apart |

Changed the sizes? Save them as a preset of your own, and you can use it in every project.

## Shape

- **Tip depth** is how far the tip goes into the model. Deeper holds better and leaves a
  larger mark.
- **Tip diameter** and **Tip length** set the cone that breaks off. A thin tip is easier to
  remove and holds less.
- **Pillar diameter** and **Base diameter** set the column and its foot.

## Bracing

Tall supports sway when the layer peels. **Bracing** ties neighbors together. **Brace every**
is the height between braces, and **Brace span** is how far apart two supports may stand to
be connected.

## Placement

![The Placement tab of the Supports tool](../img/placement.webp)

| Setting | What it does |
|---|---|
| **Spacing** | The density as a number. Slopes get fewer supports than flat undersides |
| **Overhang** | Faces closer to horizontal than this get supports. Higher supports more |
| **Lift** | How far the model floats above the plate |
| **On model** | Lets supports stand on the model where they can't reach the plate. Each one leaves a second mark, so it is off by default |
| **Inside hollows** | Supports the roof of a cavity. You can't remove those later |
| **Size by pull** | Makes a support thicker where the peel is expected to pull harder |
| **Skip marked side** | Leaves the side you marked in **Orient** to you. Spots there that need support are listed under **Issues** |

## By hand

With **Edit supports**, click the model to add a support, and click a support to select it.
You can give a selected support its own **Strength** and **Tip depth**, or remove it with
`Del`. Your edits stay when you generate again, and **Restore removed** brings back the ones
you took away.

## Areas without supports

To keep automatic supports off a face or fine detail, open **Edit supports** and choose
**Block areas**. Set a **Diameter** and click the model. Let areas overlap to cover another
shape, and click the dot in the middle of an area to remove it.

Supports go right beside a small area when that holds the spot too. In the middle of a large
one some spots can stay without a support. They are listed under **Issues**, and you can still
place a support there by hand.

An area belongs to the surface you click, so the far side of a thin wall stays free to use. It
moves, turns and scales with the model, and copies and mirror images get it too.

## Rafts

| Type | What you get |
|---|---|
| **Solid** | One closed slab. The most grip |
| **Grid** | Crossing bars. Less resin and less pull |
| **Lip** | A raft with a raised edge |
| **Web** | An irregular mesh that connects the feet |
| **None** | The supports stand on the plate with their own bases |

**Edge height** and **Bevel** shape the sloped edge that a scraper gets under, and **Margin** is
how far the raft reaches past the outer supports.

Next: [copies and plates](plates.md).
