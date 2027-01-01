# Hollowing and drain holes

Hollowing saves resin, but that is only half of it. A solid model has large layers, and the larger a
layer, the harder the film pulls on it and on your supports.

It isn't always worth it. Small or thin models have little to take out, and every hollow needs
holes that you have to rinse and fill.

## Wall

In **Prepare**, choose **Hollow**, set **Wall** and choose **Hollow**. You can change the wall
afterwards, and **Make solid** undoes it.

- **2 to 3 mm** suits most figures.
- **Thinner** saves more, but a wall can crack or bow, and narrow parts get tiny pockets of their
  own that each need a hole.
- **Thicker** closes narrow parts. That is useful: a club or an arm that stays solid needs no hole.

The wall is the same everywhere, measured from the outside. If a model has no room for a hollow
at this wall, it says **Too thin to hollow at this wall** and stays solid.

When you scale a hollow model, it is hollowed again and keeps the wall you set. If you stretch it in
one direction only, the wall gets thicker that way, never thinner.

## Infill

**Infill** puts a lattice of struts inside the hollow, to brace a thin wall or a large flat one.

![The hollow Oni cut open, with a lattice of struts inside](../img/infill.webp)

| Setting | What it does |
|---|---|
| **Cell** | The distance between struts. Smaller braces more |
| **Strut** | How thick a strut is |

Struts add area to every layer, which is what you hollowed the model to avoid. Keep it sparse,
and leave it out when the wall is strong enough alone.

## Drain holes

Every hollow needs at least two holes: one for the resin to run out, one for air to come in. With
one hole the resin stays behind, however long you wait.

*From 0.6.0.* **Suggest holes** under **Drain holes** drills them for you: one as close to the
plate as it can, one at the far end, and more where a second leg or arm needs its own. It counts the
holes you made, and a side you marked under **Orient** is only used when there is no other way. Look where
they went. Click one to remove it, and click elsewhere to put it there instead.

By hand:

1. Choose **Drain holes** and set **Diameter**. For most resins 2 to 4 mm is right. Thick resin
   needs more.
2. Click the model where the hollow is closest to the plate. During the print that hole also lets
   air in, so the hollow doesn't work as a suction cup.
3. Click a second spot at the other end, where it is easy to hide or fill.

The hole goes straight into the wall and as deep as it needs to. Click a hole to remove it.

Holes follow the model when you turn it. That also means the lowest point may be
somewhere else after that, so orient first and drill after.

## Is it really open?

Under **Issues**, a **Resin trap** is a space that no hole reaches, and a **Suction cup** is a hollow
that is sealed on the plate side while it prints. **Fix** drills into it by the shortest way from
outside. That can be the front, so look where it went. It drills one hole, and you still need
to add a second by hand.

To look inside, drag the slider on the right down. The cut is drawn as the printer will light it,
with the wall, the struts and the holes. An even wall all around is what you want to see.

Uncured resin that stays inside can crack a print weeks later. Rinse the inside through the holes,
and let light in before you close them.

Next: [supports and rafts](supports.md).
