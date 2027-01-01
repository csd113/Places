--!strict
-- The console belongs to the room. Only the encounter restarts.
local actors = {
    "editor_1", "editor_2", "editor_3", "editor_7", "editor_8",
    "editor_4", "editor_5", "editor_9", "editor_10", "editor_11",
}
local controls = {"editor_6", "editor_prop_4", "editor_light_3"}
local elapsed = 0
local lit, gate, released, label = true, false, false, false

local function restart(api, resetActors)
    api.reset_scope(controls)
    api.physics("editor_physics_1", false)
    if resetActors then
        api.reset_scope(actors)
    end
    lit, gate, released, label = true, false, false, false
end

return {
    toggle_entities = function(api, event)
        local enabled = not api.active("editor_1")
        api.set_active(actors, enabled)
        api.prompt(event.subject, if enabled then "Entities ON / OFF   [ON]" else "Entities ON / OFF   [OFF]")
        if enabled then
            elapsed = 0
            restart(api, false)
        end
    end,

    update = function(api, event)
        elapsed += event.dt
        if elapsed >= 24 then
            elapsed -= 24
            restart(api, api.active("editor_1"))
        end

        -- The ballast drops twice every six seconds.
        local phase = elapsed % 6
        local on = not ((phase >= 2 and phase < 2.22) or
            (phase >= 2.36 and phase < 2.48))
        if on ~= lit then
            api.light("editor_light_3", on)
            lit = on
        end

        -- The courier travels between Z 9 and 14 at 1.25 m/s.
        -- Replay both passes on the same clock with or without actors.
        local near = (elapsed > 0.68 and elapsed < 3.76) or
            (elapsed > 16.24 and elapsed < 19.32)
        if near ~= gate then
            api.door("editor_6", if near then "open" else "close")
            gate = near
        end
        local loose = elapsed >= 3.84 and elapsed < 20
        if loose ~= released then
            api.physics("editor_physics_1", loose)
            released = loose
        end

        -- The centre walker crosses Z 3.25 twice at 1.5 m/s.
        local show = elapsed >= 1 / 6 and elapsed < 20 - 1 / 6
        if show ~= label then
            api.toggle_label("editor_prop_4")
            label = show
        end
    end,
}
