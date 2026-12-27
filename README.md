# rex-file-viewer

Preview recently modified files and Git diffs in Rex.

![Previewing files and Git diffs, then searching for "apicart"](docs/demo.gif)

## Installation

Requires Git and [Rex](https://www.superlogical.com/rex) 1.0.1 or later on macOS or Linux.

1. Run these in a Rex terminal.

   ```sh
   brew install 2ykwang/2ykwang/rex-file-viewer
   rex-file-viewer install
   ```

2. Press <kbd>Cmd</kbd> + <kbd>E</kbd> in your project to toggle the viewer.

For sessions on a remote host, install `rex-file-viewer` there too, with Homebrew or from [Releases](https://github.com/2ykwang/rex-file-viewer/releases).

## Change the shortcut or editor

Edit the line that `rex-file-viewer install` added to `~/.config/rex/init.lua`, then run `rex config reload`.

```lua
require("rex-file-viewer").setup{ key = "cmd+j", editor = "zed" }
```

<kbd>Ctrl</kbd> + <kbd>O</kbd> opens text files and folders in your editor (`$VISUAL` or `$EDITOR` by default).

## Uninstall

```sh
rex-file-viewer uninstall
brew uninstall rex-file-viewer
```

## License

[MIT](LICENSE)
