# The window

![The OniSlicer window with the Oni on the build plate](../img/window.webp)

The three buttons at the top are the stages of a job. You can switch between them at any
time.

| Stage | Tools |
|---|---|
| **Layout** | Plate, Move, Rotate, Scale, Orient |
| **Prepare** | Hollow, Drain holes, Supports, Raft, Edit supports |
| **Export** | The estimate, the file format, the checks and the simulator |

The tools are the icons on the left, and the panel beside them belongs to the tool you
picked. On the right are the **Objects** on the plate and the **Issues** that were found.
Hover over almost any setting to read what it does.

## The view

| To do this | Do that |
|---|---|
| Turn | Drag with the left mouse button |
| Pan | Drag with the right or middle mouse button |
| Zoom | Scroll |
| Center on a spot | Double-click it |
| Fit the selected model, or everything | `F` |
| Hide all panels, and bring them back | `Tab` |

Turning and zooming can be reversed in **Edit > Preferences**.

## Layers

**3D** and **Layers** switch between the model and the layers. The layer view shows what the
printer will expose, made by the same code as the export. Zoom in to see the real pixels.

The slider cuts the model open in 3D, and goes through the layers in the layer view. The
arrow keys go one layer at a time, `Page Up` and `Page Down` ten.

## Shortcuts

| Key | What it does |
|---|---|
| `M`, `R`, `S` | Move, Rotate or Scale, in **Layout** |
| `Del` | Remove the selected model, or the selected support while you edit supports |
| `Ctrl+D` | Add a copy of the selected model |
| `Ctrl+Z`, `Ctrl+Y` | Undo and redo |
| `Ctrl+S`, `Ctrl+Shift+S` | Save the project, or save it as a new file |
| `Ctrl+O`, `Ctrl+N` | Open a project, or start a new one |

On a Mac, use `Cmd` instead of `Ctrl`.

## Projects

A project is an `.oni` file with your models, supports and settings, and all of its plates.
Each plate has its own resin and layer height. Your printer can't read a project: for that
you slice it in **Export**.

### Scenes from Lychee

*From 0.5.0.* **File > Open** also opens a scene saved by LycheeSlicer (`.lys`), or drop it on the
window. It becomes a new project, and the scene itself is never changed.

| Comes along | Stays behind |
|---|---|
| Models, where they stood, on their plates | Resin settings |
| The printer, if it is in our list, and the layer height | Blocks that keep a hollow model solid in places |
| Where each support touches the model, and how thick it is there | The columns, branches, braces and raft: they are built again here |
| Hollowing and drain holes | Models that only cut another model |

The supports show up once they are built. For a large model with hundreds of them that can take a
minute or more. Look them over before you print. A support that can't be built is listed under **Issues**.

Some makers lock a model so that it can't leave Lychee. We respect that: such a model is left out,
and you are told which one.

If Lychee saved a scene before its models were loaded, the supports are missing from the file. You
get the models, and make new supports here.

Next: [slice the Oni](first-slice.md).
