# Syndicate Theme

A dark cyberpunk palette extracted from the 1993 DOS game
[Syndicate](https://en.wikipedia.org/wiki/Syndicate_(1993_video_game)) by
Bullfrog Productions. Steel blues, burnt orange accents, and city-map cyans.

## Source of truth

**`theme-syndicate.toml`** is the canonical palette. Every application config
hard-codes the hex values (tmux, Starship, and Neovim have no TOML import
mechanism), so when you change a color in the TOML you must propagate it
manually to the files below.

## How each config derives from the TOML

### tmux (`tmux.conf`)

tmux uses `set -g …-style` directives with inline `#[bg=…,fg=…]` format
strings. There is no variable system — colors are literal hex codes.

| TOML token       | tmux usage                                     |
|------------------|-------------------------------------------------|
| `bg`             | `status-style bg`, general surface              |
| `bg_dark`        | not used (tmux has no "deeper" layer)            |
| `bg_light`       | `pane-border-style fg`, `message-style bg`       |
| `fg`             | `status-style fg`                                |
| `fg_dim`         | inactive window text, CPU/RAM label text         |
| `fg_bright`      | text on colored-bg badges (session, clock)        |
| `orange`         | session badge bg, active pane border             |
| `orange_light`   | message text fg                                  |
| `gold`           | status-right separator                           |
| `cyan`           | active window text fg                            |
| `blue_dark`      | active window bg, mode-style bg, pane border     |
| `blue`           | clock badge bg, status-right separator           |
| `blue_light`     | (available for future use)                       |
| `yellow`         | (available — hazard/caution indicator)           |
| `orange_hot`     | (available — high-priority alert bg)             |

**Style approach**: colored-background "blocks" with bright foreground text,
matching the Syndicate HUD panel aesthetic (`[style] approach = "bg-blocks"`).

### Starship (`starship.toml`)

Starship supports `bg:` and `fg:` in style strings but not variables. Each
`[section].style` string contains the literal hex values.

| TOML token       | Starship usage                                   |
|------------------|--------------------------------------------------|
| `orange`         | directory segment bg, success prompt char         |
| `fg_bright`      | directory / branch segment fg                    |
| `blue`           | git_branch bg                                    |
| `blue_dark`      | git_status bg                                    |
| `cyan`           | git_status fg                                    |
| `brown_dark`     | AWS env_var bg                                   |
| `gold`           | AWS env_var fg                                   |
| `green`          | success prompt char                              |
| `red`            | error prompt char                                |
| `bg`             | time bg                                          |
| `fg_dim`         | time fg                                          |
| `yellow`         | (available — warning segment)                    |
| `orange_hot`     | (available — urgent segment)                     |

### Neovim (`nvim/colors/syndicate.lua`)

The colorscheme defines a `local p = { … }` palette table at the top, then
applies it to highlight groups via `nvim_set_hl`. The palette keys map 1:1 to
the TOML `[palette]` keys.

| TOML token        | Neovim usage (selected highlights)               |
|-------------------|--------------------------------------------------|
| `bg_dark`         | NormalFloat, Pmenu, statusline, Telescope bg     |
| `bg_shadow`       | (available — popup overlay bg)                   |
| `bg`              | Normal bg, SignColumn, WinBar                    |
| `bg_light`        | CursorLine, ColorColumn, indent guides           |
| `fg_dim`          | Comment, LineNr, Operator, Delimiter              |
| `fg`              | Normal fg, Identifier, @variable                  |
| `fg_bright`       | Function, Cursor, mode badge text                |
| `fg_glow`         | (available — bright constants, UI flash)         |
| `blue_dark`       | Visual, PmenuSel, selection bg, TabLineSel        |
| `blue`            | PreProc, @module, borders, Telescope border       |
| `blue_light`      | String, Type, @constructor, diagnostics Info     |
| `cyan`            | MiniStatuslineModeNormal, diagnostics Info       |
| `cyan_vivid`      | search highlight accent, IncSearch               |
| `orange_dark`     | Search bg                                        |
| `orange`          | Keyword, Statement, accent, Todo bg              |
| `orange_light`    | Number, Constant, Warning diagnostics            |
| `orange_hot`      | @comment.error bg, urgent TODO                   |
| `gold`            | Number, SpecialChar, @comment.todo bg, Command mode |
| `yellow`          | @comment.hack bg                                 |
| `green`           | GitSignsAdd, Visual mode, success prompt         |
| `green_olive`     | (available — doc comments, annotations)          |
| `brown_dark`      | (available — subtle bg accent)                   |
| `brown`           | @lsp.type.decorator, annotations                 |
| `brown_brick`     | (available — tag/attribute accent)               |
| `gray`            | @punctuation.bracket, @operator                  |
| `red`             | DiffDelete, error border, Replace mode           |
| `red_light`       | DiagnosticError, ErrorMsg, GitSignsDelete        |

## Adding a new color

1. Add the hex value under `[palette]` in `theme-syndicate.toml` with a
   comment describing its game-screenshot source.
2. If it has a semantic role, add an alias under `[semantic]`.
3. Propagate to each config:
   - **tmux.conf** — update the relevant `set -g …-style` line.
   - **starship.toml** — update the `style = "…"` string in the section.
   - **nvim/colors/syndicate.lua** — add the key to `local p`, then use it
     in the appropriate `hl(…)` calls.
4. Update `theme-preview.html` — add a swatch and use the color in mockups.

## File inventory

```
theme-syndicate.toml          # canonical palette (source of truth)
theme-preview.html            # visual preview (open in browser)
THEME.md                      # this guide
tmux.conf                     # tmux status bar + pane styling
starship.toml                 # shell prompt segments
nvim/colors/syndicate.lua     # Neovim highlight groups
nvim/lua/plugins/colorscheme.lua  # activates the syndicate colorscheme
```
