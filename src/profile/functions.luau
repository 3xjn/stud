local profiler = game:GetService("ScriptProfilerService")
local player = assert(game.Players.LocalPlayer, "no local player")
local data, running, connection
local function cleanup()
    if connection then connection:Disconnect() end
    if running then
        profiler:ClientStop(player)
        running = false
    end
end
-- Keep cleanup in Studio even if the calling process exits.
local watchdog = task.delay(seconds + 9, cleanup)
local ok, err = pcall(function()
    connection = profiler.OnNewData:Connect(function(who, json)
        if who == player then data = json end
    end)
    profiler:ClientStart(player, 1000)
    running = true
    task.wait(seconds)
    profiler:ClientStop(player)
    running = false
    -- Requesting on the stop tick can leave Studio collecting across runs.
    task.wait(0.25)
    profiler:ClientRequestData(player)
    local deadline = os.clock() + 6
    while not data and os.clock() < deadline do task.wait(0.05) end
    assert(data, "timed out waiting for ScriptProfilerService")
end)
cleanup()
if coroutine.status(watchdog) == "suspended" then task.cancel(watchdog) end
assert(ok, err)
local d = profiler:DeserializeJSON(data)
local elapsed = (d.SessionEndTime - d.SessionStartTime) / 1000
assert(math.abs(elapsed - seconds) < 1, "unexpected profiler interval, check for another active profiler")
-- Encode sparse child maps as edges before JSON serialization.
local nodes = {}
for i, node in d.Nodes do
    local edges = {}
    for fn, child in node.Children or {} do
        table.insert(edges, {tonumber(fn), child})
    end
    nodes[i] = {node.Duration, node.TotalDuration, edges}
end
local roots = {}
for _, category in d.Categories do table.insert(roots, category.NodeId) end
return game.HttpService:JSONEncode({nodes=nodes, roots=roots, functions=d.Functions, elapsed=elapsed})
