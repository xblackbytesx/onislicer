# Orienting a model

The angle decides where the supports go, how large each layer is, and how long the print takes.
These three often pull in different directions, so there is rarely one right answer.

## What to look for

- **The side people will see** should face up or away from the plate. Every support leaves a mark.
- **Large flat undersides** pull hard on every peel. Tilt them, and the area of a layer grows
  gradually instead of all at once.
- **Height** sets the print time, whatever is on the plate. Lying down is faster, and often needs
  more supports.

For a figure, leaning back by 20 to 45 degrees is a good start: the supports end up at the back and
under the base. A part with a flat side can often stand on the plate as it is.

## Auto-orient

**Orient**, then **Auto-orient**, tries hundreds of angles and picks the one with the smallest
area to support. On its own it doesn't know which side is the front, so tell it:

1. Choose **Mark the side** and click the model where it should come out clean. A green arrow shows
   the side.
2. Set **Reach** to how far around that spot the side goes. 60° covers a face and what curves away
   from it, 90° covers that whole half of the model.
3. Choose **Auto-orient** again.

![The Oni turned by Auto-orient, with the arrow on the marked side](../img/orient.webp)

Right after, the bar at the bottom says what it cost: how much more area needs support than without
the mark.
Some models have no angle that keeps the side free, and then you get the one with the least there.

Take the result as a suggestion. It only looks at the area to support, not at the marks you mind
most or at the print time. In **Edit > Preferences** you can let it try more angles, or fewer.

A marked side still gets supports where it needs them, because a mark is better than a failed print.
Rather do that side by hand? Turn on **Skip marked side** under
[Placement](supports.md#placement).

## Place on face

Choose **Place on face** and click a flat side to put it on the plate. This is the quick way for
mechanical parts, and for a base that was exported at an odd angle.

A model that stands on little for its size gets a **Weak hold** warning under **Issues**.

## Turning by hand

**Rotate** has a field for each axis, and rings around the model to drag. When you tilt a model that
has supports, they are made again for the new angle. **Reset** goes back to how the file came in.

**Mirror**, also under **Rotate**, makes the mirror image, for a left and a right hand for example.
Drain holes and supports you placed by hand go along.

Next: [hollowing and drain holes](hollowing.md).
