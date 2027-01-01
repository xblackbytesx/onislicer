# Checking your print

A failed print costs hours, and most failures can be seen beforehand. OniSlicer checks the plate by
itself after every change. What it finds is on the right, under **Issues**.

## Issues

![A hollow Oni without drain holes: the resin trap is listed and shown in the model](../img/issues.webp)

Click an issue to go to the spot. **Fix** is there when OniSlicer can solve it, and you can undo it
like any other step. What each issue means is listed in
[Slice the Oni](../getting-started/first-slice.md#6-check-it).

Not all of them are equally serious:

- **Red** will fail or leave liquid resin behind: islands and resin traps.
- **Yellow** depends on your printer and resin: suction cups, collisions, a weak hold, spots
  without a support and supports that may be too weak.

Two of them are estimates. **Weak hold** and **Support likely too weak** are based on typical
numbers for how hard a layer pulls, not on measurements of your printer. If a model has always printed
well for you, trust that.

Suction cups under 100 mm² rarely matter. You only see how many there are, with a button to list
them.

Would you rather check when it suits you? Turn the checks off in **Edit > Preferences**, and use
**Check now**.

## Thin walls

*From 0.6.0.* The ruler button above the 3D view, or **View > Wall thickness**, colors every wall that
is thinner than the limit you set: yellow near the limit, red the thinner it gets. What keeps its own color
is thick enough.

![The Oni with its thin parts in yellow and red](../img/thickness.webp)

It starts at 1 mm. What is safe depends on your resin and on how the part is used, so move the limit
and watch what lights up first. A long part breaks sooner than a short one that is just as thin.

- Thickness is measured straight in from the surface, to the other side or to the hollow.
- Points and sharp edges always light up. That is fine, they are thin by nature.
- Look at the model at the size you will print it: scaling down makes every wall thinner.
- Infill and drain holes are not counted.

## Before and after the slice

You can slice while the checks are still running. If something serious is already known, you are asked
first. You decide, with one exception: a plate that is too tall for the printer isn't sliced.

When the slice is done, a card shows what is in the file. It lists every island with its layer, and
a click takes you there. This check looks at every layer it writes, so it also runs with the
automatic checks off.

## The layers

Switch to **Layers** and go through them once with the slider or the arrow keys. This is what
to look for:

- **New parts** should start on a support or on the layer below. A red circle marks an island.
- **Walls** should be closed and even.
- **Sudden jumps** in area pull the hardest. If a layer is suddenly much larger than the one below,
  another angle may help.

Zoom in until you see separate pixels and you are looking at exactly what the printer lights up.
Further out it is a preview.

## The simulator

**Simulate the print**, in **Export** and in the **View** menu, plays the print from the first layer
to the last. The model hangs from the plate as it does in the printer.

![The simulator, with the Oni hanging from the plate](../img/simulator.webp)

It follows the real print time, so slow bottom layers look slow. Choose how long the whole print takes
to play, from 15 seconds to 5 minutes. `Space` pauses, and `Esc` closes it. In **Layers** it shows
the layer that is lit at that moment.

It is a good way to see which parts start on their own before the rest reaches them, and which way
up a hollow and its holes hang. It doesn't simulate the resin or the forces.

## A second opinion

OniSlicer is young. Open your first files in [UVtools](https://github.com/sn4k3/UVtools) as well,
and start with a small print when you use a new printer or file format.

Next: [print settings](print-settings.md).
