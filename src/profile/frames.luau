local intervals = {}
local connection = game:GetService("RunService").RenderStepped:Connect(function(dt)
    table.insert(intervals, dt)
end)
local ok, err = pcall(task.wait, seconds)
connection:Disconnect()
assert(ok, err)
return game.HttpService:JSONEncode(intervals)
