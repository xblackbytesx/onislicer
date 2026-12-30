# Printer, resin and exposure

Three choices at the top right decide the exposure and everything that goes with it: the
**printer**, the **resin** and the **layer height**. OniSlicer looks up the settings that
belong to that combination.

- **Printer** sets the build volume, the pixels of the screen, the file format, and whether
  the layer is peeled by lifting the plate or by tilting the vat.
- **Resin** is one exact bottle. Colors have their own entry, because pigment changes the
  exposure.
- **Layer height** lists the heights that resin has settings for.

The number next to them is the **normal exposure** that comes out. Hover over it for the
bottom exposure and where the settings come from. Click it to open the
[print settings](../in-depth/print-settings.md).

## How far to trust a profile

Every profile says where its numbers come from. You see it in the print settings, and in
**Export** next to **Settings**.

| It says | Where it comes from |
|---|---|
| print-verified | Printed with these settings, and it worked |
| manufacturer setting | The resin maker's settings for this printer and layer height |
| community-proven | Other people print with them |
| vendor range baseline | The middle of the range the maker gives |
| estimated | Worked out from another layer height or printer |
| unverified | No record of where they came from |
| measured by you | You ran an exposure test and ticked **Tested on my printer** |

A warning sign in front of the exposure means the numbers are only a starting point.

## Dial it in

Even a good profile is worth an exposure test. Your film, the temperature and the age of
the screen all shift the result.

1. Slice an exposure test you trust, with the profile as it is.
2. Print it, and change **Normal exposure** based on what you see. Details that are missing
   or too thin need more, and holes and gaps that closed up need less.
3. When it is right, tick **Tested on my printer** at the bottom of the print settings.

Your numbers are saved as your own settings for that resin, printer and layer height. The
original stays, and **Back to the original** brings it back.

## Add your own

Choose **Printers and resins** in the menu with the gear. You can add printers and bottles
there, set a price and density for the cost and weight, and import a profile file.
[Your printers and resins](../in-depth/library.md) goes through it.

A resin has settings for one layer height and you want another? Use **Another layer height**
at the bottom of the print settings. It copies the numbers, so adjust the exposure and run a
test: exposure doesn't scale with thickness in a simple way.

Next: [the window](window.md).
