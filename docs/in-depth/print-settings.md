# Print settings

Click the exposure time at the top right to open the print settings. They belong to one
resin, on one printer, at one layer height.

![The print settings with exposure and wait times](../img/settings.webp)

Change a number and it is saved as your own settings. The original isn't touched, and
**Back to the original** removes yours again.

## Exposure

| Setting | What it does |
|---|---|
| **Normal exposure** | How long each layer is lit. This is the number an exposure test is for |
| **Bottom exposure** | How long the first layers are lit, so they hold on to the plate |
| **Bottom layers** | How many layers get the bottom exposure |
| **Transition layers** | Layers over which the exposure eases down from bottom to normal |

Too little exposure costs you detail, and supports that let go. Too much makes the print
grow: holes close up and edges get soft. Bottom exposure is only about grip, so change it
when a print lets go of the plate or won't come off it.

## Waits

Slicers have many names for these. In OniSlicer they are named after when they happen.

| Setting | What it does | Also known as |
|---|---|---|
| **Wait before exposure** | Lets the resin settle under the part before the light comes on | Light-off delay, rest after retract |
| **Wait after exposure** | Gives the layer time before it is peeled | Rest before lift |
| **Wait after lift**, or **after tilt** | Lets resin flow back under the part | Rest after lift |

With **Bottom layers differ** you give the bottom layers their own waits. They cover the
largest area, so the resin needs more time to settle there. Thick or cold resin needs longer
waits too.

## Lift

| Setting | What it does |
|---|---|
| **Lift height** | How far the plate rises to peel the layer off the film |
| **Lift speed** | Slower peels more gently and takes longer |
| **Retract speed** | How fast the plate comes back down |

Printers that tilt the vat have no lift, so for those you won't see these.

## Pixels

**Anti-aliasing** puts gray pixels along the edges to soften the steps between pixels. You
can choose ×2, ×4 or ×8. It is off for printers whose screen can't show gray.

**Size correction** in X and Y grows or shrinks everything that is lit, to make up for light
that bleeds sideways. Use a negative value if holes print too small. Get the exposure right
first, because it changes the size as well.

## Tested on my printer

Tick this once an exposure test confirms your numbers. The profile then says **measured by
you**, and the warning goes away.

Next: [your printers and resins](library.md).
