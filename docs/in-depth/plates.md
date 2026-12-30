# Copies and plates

## More on one plate

An extra model on the same plate hardly takes extra time, because every layer is lit at once. The
tallest one decides how long the print takes.

In **Layout**, **Plate** has what you need:

- **Add model** opens a file. You can also drop files on the window.
- **Arrange** lays everything out so that nothing overlaps. A model you locked stays where it is.
- **Duplicate** adds copies of the selected model where there is room, with its hollow, holes and
  supports. `Ctrl+D` adds one. Fewer than you asked for? Use **Arrange** to make room and add the
  rest.

Prepare a model completely before you copy it, and you only do the work once. Later changes are
for one copy only.

![Three of the Oni on the first of two plates](../img/plates.webp)

## The object list

Everything on the plate is listed on the right, under **Objects**.

- Double-click a name to change it.
- The **lock** keeps a model from being moved, turned or scaled.
- A **wrench** means the mesh has holes or bad edges and may slice wrong. Click it to repair the
  model, and check the result in the layer view.
- Right-click for the rest: copy a model to a new plate, or move it to another one.

## More than one plate

When it doesn't all fit, or when parts need different settings, add a plate with **+** in the bar
at the top left. Click a number to switch, and right-click it to remove that plate.

| The same for every plate | Its own on each plate |
|---|---|
| The printer and the file format | The resin and the layer height |

A new plate starts with the resin and layer height of the one you were on. So you can print the
figure at 30 µm on one plate and its base at 50 µm on another, in one project.

Supports are made for one layer height, because thinner layers can have small loose pieces that
thicker ones don't. If you change the layer height afterwards, choose **Regenerate** under
**Supports**, and look under **Issues** again. What you did by hand stays.

*From 0.5.0.* **Issues** and **Supports** tell you when supports were made for another layer height.
**Regenerate them** under **Issues** makes all of those on the plate again.

## Slicing them all

In **Export**, **Slice** writes the plate you are looking at. **Slice all plates** asks for a folder
and writes a file for every plate that has something on it.

The file name says which plate it is, followed by the printer, resin, layer height and print time.
Type a **Name** to put your own word in front.

Next: [checking your print](checking.md).
