# Your printers and resins

**Printers and resins**, in the menu with the gear, holds everything OniSlicer can choose from. What
comes with the app is never overwritten: your changes are kept beside it.

![The list of resins with the settings of one bottle](../img/library.webp)

## Add a resin

Is your bottle not in the list?

1. Under **Resins**, pick the one closest to yours. The same kind of resin in the same color is
   a better start than another resin from the same brand.
2. Type the vendor and name under **A new resin** and choose **Add**.
3. Choose **Use for this job**.
4. Open the [print settings](print-settings.md), fill in the exposure from the bottle or the maker's
   website, and run an exposure test.

The new resin starts with a copy of the settings for your printer, marked **unverified**.

Colors deserve their own entry. Pigment blocks light, so black and white from the same maker
rarely need the same exposure.

## Weight and cost

Each resin has a **Density** and a **Price** per liter. With those, **Export** shows the weight and
the cost of a print. Leave the price at 0 to hide the cost.

The estimate is for the resin that is cured. What drips off or stays in the vat isn't counted.

## Which settings are used

Under **Settings** you see every set that a resin has: the layer height, the printer it is for,
where it comes from, and the normal and bottom exposure. At your layer height, the first of these
that exists is used:

1. The settings for your printer.
2. The settings for any printer.
3. The settings for another printer. They are a guess, so you get a warning next to the exposure.

You can only choose layer heights that the resin has settings for. To add one, use
**Another layer height** at the bottom of the print settings.

## Add a printer

Under **Printers**, pick the one most like yours and type a name under **A new printer**. Then change
what differs:

| Setting | What it is |
|---|---|
| **Resolution** and **Pixel size** | From the maker's specifications. Together they make the build area, so check that it comes out right |
| **Build height** | The tallest print that fits |
| **Mirror** | How the printer flips the picture. If this is wrong, prints come out mirrored |
| **Layer release** | Whether the plate lifts or the vat tilts |
| **Gray pixels** | Whether the screen can show gray, for anti-aliasing |
| **File format** | What the printer reads |

Start with something small that has text on it. If you can read it, the mirror setting is right.

A printer we should have? [Tell us](https://github.com/xblackbytesx/onislicer/issues) once it works,
and others won't have to find out again.

## Share a profile

**Export** in the details of a resin or printer writes it to a file. **Import** reads such a file. Did
you test a resin on your printer? Others would be glad to have it.
