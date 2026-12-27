-- Written by `rex-file-viewer install`, which replaces this file. Change the settings where init.lua
-- calls setup instead.
local program = "@PROGRAM@"
local name = "rex-file-viewer"
local terminal = "com.superlogical.terminal"

local function check(result, err)
  if err ~= nil then
    error(err, 0)
  end
  return result
end

local function toggle(ctx, editor)
  local process = check(rex.block.call(terminal, "process", {}))
  -- A viewer that was started in a shell isn't the first process of its pane. Closing that pane
  -- would close the shell too.
  if process.child and process.child.name == name then
    check(rex.call("block.close", { session_id = ctx.session_id, block_id = ctx.block_id }))
    return
  end

  local cwd = process.foreground and process.foreground.cwd or process.home
  -- On another host the program can be in another place, but the login shell finds it.
  local viewer = ctx.server and name or program
  local command = { viewer, cwd }
  if editor then
    -- The startup files of the login shell would replace what the pane's `env` option sets.
    command = { "/usr/bin/env", "VISUAL=" .. editor, viewer, cwd }
  end
  check(rex.session.new_layer{
    bounds = { 0.05, 0.05, 0.9, 0.9 },
    focus = true,
    layout = rex.layout.block{
      flavor = terminal .. ".shell",
      options = { command = command, cwd = cwd },
    },
  })
end

return {
  ---@param options { key: string | false | nil, editor: string? }?
  setup = function(options)
    options = options or {}
    rex.action{
      name = "rex_file_viewer",
      title = "View Files",
      description = "View the files in this folder, and what changed in them.",
      keywords = "viewer preview diff changes",
      run = function(ctx) toggle(ctx, options.editor) end,
    }
    local key = options.key
    if key == nil then
      key = "cmd+e"
    end
    if key then
      rex.bind(key, "rex_file_viewer")
    end
  end,
}
