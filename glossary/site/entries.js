// Codes are permanent. Requests, links and media files all refer to them.
export const title = "reMarkable Studio Glossary";
export const intro =
  "Use a name or code to ask for changes, like “Make S01 narrower.” Each example lists what you can adjust.";
export const app = { name: "reMarkable Studio", href: "https://github.com/alexgorbatchev/remarkable-studio-rust" };

// The part of the interface each example shows, in CSS pixels.
export const size = { width: 480, height: 288 };

// The first letter of each code selects its group.
export const groups = { W: "Window", C: "Canvas", S: "Side Panel", T: "Timelapse" };

// Codes of removed entries. Never give one to something else.
export const retired = [];

export const entries = [
  {
    code: "W01",
    name: "Studio window",
    description:
      "The whole viewer: title bar on top, the canvas in the middle, the side panel on the right and the timelapse bar along the bottom.",
    adjustments: [
      ["Side panel", "It sits beside the canvas now; it could fold away to leave the whole width to the painting."],
      ["Narrow windows", "The two columns stay now, however small the window; the panel could move below the canvas."],
    ],
    keywords: "layout page screen viewer app overview",
  },
  {
    code: "W02",
    name: "Title bar",
    description: "The strip across the top. It holds the live dot, the painting’s title, the canvas stats and the action buttons.",
    adjustments: [
      ["Height", "One compact row now; two rows would leave space for a long title."],
      ["Arrangement", "Title, stats and buttons spread across the row now; the stats could sit next to the title."],
    ],
    keywords: "header top bar toolbar",
  },
  {
    code: "W03",
    name: "Live dot",
    description: "A glowing green dot before the painting’s title. New strokes appear on the canvas by themselves while it is green.",
    adjustments: [
      ["Glow", "Soft and steady now; it could pulse each time strokes arrive."],
      ["Label", "A bare dot now; it could say “Live” beside it."],
    ],
    keywords: "connected online status indicator light websocket",
  },
  {
    code: "W04",
    name: "Lost connection dot",
    description: "The dot turns red and stops glowing when the studio stops answering. The viewer tries again about every second.",
    adjustments: [
      ["Prominence", "Only the small dot changes now; a message could appear over the canvas."],
      ["Retry", "The viewer keeps trying on its own now; there could also be a button to reconnect."],
    ],
    keywords: "offline disconnected red error status websocket",
  },
  {
    code: "W05",
    name: "Canvas stats",
    description:
      "Small gray text in the title bar: revision, strokes, points and estimated file size, then the device model and page orientation. The figures describe the newest revision, also during a replay.",
    adjustments: [
      ["Contents", "Every figure shows at once now; points and file size could move into a tooltip."],
      ["Emphasis", "All figures look alike now; the revision could stand out."],
    ],
    keywords: "counter numbers file size kb points profile paper pro portrait landscape metadata",
  },
  {
    code: "W06",
    name: "Action buttons",
    description:
      "Three buttons at the right end of the title bar: one shows the coordinate grid, two download the painting as an .rm file or a PNG.",
    adjustments: [
      ["Grouping", "The grid button and the downloads share one row now; a gap could set the downloads apart."],
      ["Export menu", "Each format has its own button now; one Export button could open a menu."],
    ],
    keywords: "export download save rm png grid toolbar",
  },
  {
    code: "C01",
    name: "Canvas",
    description: "The painting as the device would show it, centered with a soft shadow. It updates when a new batch of strokes arrives.",
    adjustments: [
      ["Size", "The page always fits the window now; it could be zoomed and panned."],
      ["Shadow", "Wide and soft now; a thin border could mark the page’s edge instead."],
    ],
    keywords: "painting page picture artwork stage preview paper",
  },
  {
    code: "C02",
    name: "Blank canvas",
    description: "An empty page, shown before the first batch and at revision 0 of every painting.",
    adjustments: [
      ["Hint", "The page is empty now; it could say how to send the first batch."],
    ],
    keywords: "empty state new start white page",
  },
  {
    code: "C03",
    name: "Coordinate grid",
    description:
      "Thin blue lines with small numbers along the top and left edges, drawn over the painting after pressing Grid 0..1000. The button turns blue while the grid is on.",
    adjustments: [
      ["Line spacing", "A line every 100 units now; it could be every 50 for finer placement."],
      ["Strength", "Every second line is a little darker now; all lines could be equally faint."],
    ],
    keywords: "ruler guides overlay numbers lines axes",
  },
  {
    code: "C04",
    name: "Coordinate readout",
    description:
      "A small dark label in the canvas’s lower left corner. It follows the pointer with its x and y position, a sample of the color there and its code.",
    adjustments: [
      ["Position", "Fixed in a corner of the page now; it could follow the pointer or move into the timelapse bar."],
      ["Visibility", "Always there now; it could show only while the pointer is over the painting."],
    ],
    keywords: "eyedropper color picker hover hud swatch hex pointer position",
  },
  {
    code: "S01",
    name: "Side panel",
    description: "The column at the right of the canvas, with the layer list above the latest batch.",
    adjustments: [
      ["Width", "A fixed column now; it could be dragged wider for long commands."],
      ["Sections", "Both sections are always open now; each could fold."],
    ],
    keywords: "sidebar aside right column inspector",
  },
  {
    code: "S02",
    name: "Layer list",
    description: "One row per layer under the heading Layers, topmost layer first. Each row gives the layer’s name and its number of strokes in the newest revision.",
    adjustments: [
      ["Density", "Each layer is a separate box with a gap now; plain rows would fit more."],
      ["Row details", "Name and stroke count now; a small picture of the layer could be added."],
    ],
    keywords: "layers stack rows order strokes count",
  },
  {
    code: "S03",
    name: "Active layer",
    description: "The row with a blue border. New strokes go to this layer unless a batch names another one.",
    adjustments: [
      ["Highlight", "Only the border changes now; the row could also be filled."],
    ],
    keywords: "selected current layer highlighted row",
  },
  {
    code: "S04",
    name: "Hidden layer",
    description: "A row that starts with an open circle instead of a filled one. Its strokes are kept but do not show on the canvas.",
    adjustments: [
      ["Dimming", "Only the circle changes now; the whole row could fade."],
      ["Marker", "An open circle now; a crossed-out eye would be clearer."],
    ],
    keywords: "invisible visibility eye toggle circle off",
  },
  {
    code: "S05",
    name: "Latest batch",
    description:
      "The painting commands behind the revision on the canvas, in a dark box under the heading Latest Batch DSL. It changes with the timeline slider.",
    adjustments: [
      ["Height", "A long batch scrolls inside its box now; the box could fill the rest of the panel."],
      ["Highlighting", "Plain text in one color now; commands and colors could stand out."],
    ],
    keywords: "dsl code script commands log source",
  },
  {
    code: "T01",
    name: "Timelapse bar",
    description: "The strip along the bottom for replaying the painting: play button, speed button, timeline slider and revision label.",
    adjustments: [
      ["Arrangement", "Everything is in one row now; the slider could have a row of its own."],
      ["Visibility", "Always there now; it could hide until the painting has more than one revision."],
    ],
    keywords: "footer player controls bottom bar playback transport",
  },
  {
    code: "T02",
    name: "Timeline slider",
    description: "Drag it to any revision, from the blank page at the left to the newest at the right. The canvas and the latest batch follow.",
    adjustments: [
      ["Step marks", "A plain track now; it could have a tick for each revision."],
      ["Preview", "The canvas itself changes while dragging now; a small picture could appear above the handle."],
    ],
    keywords: "scrubber range seek history undo progress",
  },
  {
    code: "T03",
    name: "Play button",
    description: "Starts the replay from the revision on the canvas, or from the blank page when the newest is showing. It says Pause while playing.",
    adjustments: [
      ["Label", "Words now; a play and pause symbol would take less space."],
      ["Prominence", "It looks like every other button now; it could be filled with the accent color."],
    ],
    keywords: "play pause start stop timelapse replay",
  },
  {
    code: "T04",
    name: "Speed button",
    description: "Shows the replay speed. Each press moves to the next one: 1x, 2x, 4x, 8x, then back to 1x.",
    adjustments: [
      ["Choice", "One press moves to the next speed now; a menu could show all of them."],
      ["Width", "It fits its label now; a fixed width would keep the slider still."],
    ],
    keywords: "fast slow rate multiplier 2x",
  },
  {
    code: "T05",
    name: "Revision label",
    description: "Gray text at the right end of the timelapse bar: the revision on the canvas, then the newest one.",
    adjustments: [
      ["Position", "At the far end now; it could sit above the slider’s handle."],
      ["Contents", "Two numbers now; it could add when the revision was painted."],
    ],
    keywords: "rev counter position number history",
  },
  {
    code: "T06",
    name: "Timelapse replay",
    description: "The painting builds up one batch at a time while the slider, revision label and latest batch keep pace. It stops at the newest revision.",
    adjustments: [
      ["Transition", "Each batch appears at once now; it could fade in."],
      ["End", "It stops at the newest revision now; it could start over."],
    ],
    keywords: "animation playback movie history motion",
    clip: true,
  },
];
