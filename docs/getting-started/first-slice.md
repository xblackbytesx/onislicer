# Slice the Oni

This is a complete job, from an empty plate to a file. The model is our mascot, the Oni. It
is 57 mm tall, and it has what makes real miniatures interesting: thin horns, a club that
hangs free, and a big round head that you don't want to print solid.

The pictures use an Elegoo Saturn 4 Ultra with a standard gray resin at 50 µm.
[Choose your own printer and resin](setup.md) first.

## 1. Add the model

In **Layout**, choose **Add shape**, then **Oni**.

## 2. Orient it

Standing up, the soles and the chin would be large flat areas, and the supports would end up
under the face. Leaning back, the area of a layer changes gradually and the supports move to
the back.

Choose **Rotate** and set **X** to **-30°**.

![The Oni leaning back by 30 degrees](../img/rotate.webp)

**Orient** can look for an angle by itself. It goes for the smallest area to support, so
first mark the side you want to keep clean with **Mark the side**. **Reach** sets how far
around that side it should stay away. [Orienting a model](../in-depth/orienting.md) has more on
choosing an angle.

For a model that should stand on a flat side, choose **Place on face** in **Orient** and
click that side.

## 3. Hollow it

Hollow, the Oni takes about 10 ml of resin instead of 16. More important is what a solid head does
to the peel: the larger the area of a layer, the harder it pulls on the film and on your supports.

1. In **Prepare**, choose **Hollow**.
2. Set **Wall** to **2.5 mm** and choose **Hollow**.

![The hollow Oni cut open with the slider, with an even wall all around](../img/hollow.webp)

Why not thinner? At 2 mm the eyes and the club get tiny pockets of their own, and each of
those would need a hole. At 2.5 mm they stay solid and there is one cavity left. Drag the
slider down to look inside.

**Infill** adds a lattice that braces a thin wall. A model this size doesn't need it, and it
adds area to every layer again.

## 4. Let the resin out

A closed cavity keeps liquid resin inside: a **resin trap**. It needs two holes, one for the
resin to run out and one for air to come in.

1. Choose **Drain holes** and set **Diameter** to **3 mm**.
2. Turn the view until you look at the Oni from below, and click under the skirt, between
   the legs. That is close to the lowest point while it prints, so resin drains and no
   vacuum builds up.
3. Turn to the back of the head and click between two curls.

![A drain hole under the skirt, seen from below](../img/drain.webp)

Both spots are easy to hide or fill later. Click a hole to remove it again. More about walls,
infill and holes is in [Hollowing and drain holes](../in-depth/hollowing.md).

## 5. Raft and supports

1. Choose **Raft** and set **Type** to **Solid**.
2. Choose **Supports**, keep **Medium** and **Normal**, and choose **Generate**.

![The Oni on its raft with braced supports](../img/supports.webp)

You get a little over a hundred supports. Where the peel is expected to pull harder, they are
made thicker by themselves. Not happy with one? With **Edit supports** you click to add,
select or remove them, and your changes stay when you generate again.

[Supports and rafts](../in-depth/supports.md) explains all the settings.

## 6. Check it

Look under **Issues** on the right. With the steps above it should say **Nothing found**.
If your holes or angle are a little different, you may see some of these:

| Issue | What it means | What helps |
|---|---|---|
| **Island** | A part starts in mid-air and would end up in the vat | **Fix** adds a support |
| **Resin trap** | Liquid resin can't get out | **Fix** drills a hole. Check where it goes |
| **Suction cup** | A hollow is sealed while it prints and pulls a vacuum | **Fix** drills a vent on the plate side |
| **Collision** | Two models run into each other | Move one of them |
| **Weak hold** | The model stands on very little for its size and may come loose from the plate | **Fix** puts a raft under its supports. Without supports, turn it onto a larger flat side |
| **Point left without a support** | An overhang that no support could reach | **Fix** adds one, or change the angle |
| **Support likely too weak** | The peel may pull harder than the tip can hold | Add one beside it, or use a denser spacing |

Click an issue to see the spot. [Checking your print](../in-depth/checking.md) says how
serious each one is.

## 7. Slice

**Export** shows the resin, the weight, the print time and the exposure it will use.

![The Export panel with the estimate and the checks](../img/export.webp)

1. **Format** is already the one your printer uses. Some newer ChiTu boards need the
   encrypted `.ctb`.
2. Choose **Slice** and pick a place for the file.
3. The layer view follows along. When it is done, a card shows if there are islands or resin
   traps in the file.

![A finished slice: the wall of the hollow head and the supports around it](../img/sliced.webp)

Go through the layers once. You should see an even wall. The dots inside it are the
supports that hold up the roof of the hollow, and every new part should start on a support or on
the layer below.

**Simulate the print** plays the whole job back, hanging from the plate at the pace of the
real print.

## 8. Before you print

Open the file in [UVtools](https://github.com/sn4k3/UVtools) for a second opinion. OniSlicer
is young, and the
[README](https://github.com/xblackbytesx/onislicer#printers-and-formats) lists which file
formats have been checked and which have not been tried on a printer yet.

Printed the Oni? We would love to see it, and to hear which printer, resin and exposure you
used. [Tell us how it went](https://github.com/xblackbytesx/onislicer/issues).
