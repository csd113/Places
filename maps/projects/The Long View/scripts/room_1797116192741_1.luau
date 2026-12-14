-- The Long View
local shortcut, streetSwitch = "editor_6", "editor_prop_141"
local settled, returned, visited, lit = false, false, false, false
local rang, answered, bellTime, insideTime = false, false, 0, 0
local settling = 0
local step, echo = 0, 0
local chair, guest, scream = "small", "waiting", 0
local street = "bright"

-- Each house owns its actor, door and clock. Positive direction faces south.
local function house(spawn, door, x, direction)
    return { spawn = spawn, door = "editor_" .. door, id = "resident" .. door,
        x = x, dir = direction, home = 34 - direction * 9,
        outside = 34 - direction * 4, phase = "waiting", time = 0 }
end
local homes = {
    house("editor_copy_2", 1, 10, 1), house("editor_copy_1", 4, 30, 1),
    house("editor_14", 3, 50, 1), house("editor_copy_3", 2, 10, -1),
    house("editor_copy_4", 5, 30, -1), house("editor_copy_5", 7, 50, -1),
}

local function near(p, x, z, radius)
    return (p.x - x)^2 + (p.z - z)^2 < radius^2
end

local function visit(api, p, h, dt)
    if h.phase == "done" then return end
    local door = api.door_status(h.door)
    h.time += dt
    if h.phase == "waiting" then
        api.spawn(h.spawn, h.id)
        h.phase = "spawned"
        return
    end
    if not api.exists(h.id) then return end
    local a = api.actor(h.id)
    if h.phase == "spawned" then
        api.door(h.door, "open")
        h.phase = "opening"
    elseif h.phase == "closing" then
        -- Never retire on a timer. A blocked leaf or a witness inside keeps the actor alive.
        if door.phase == "closed" and not door.obstructed and not a.player_visible
            and near(a, h.x, h.home, 0.55) then
            api.despawn(h.id)
            h.phase = "done"
        elseif door.phase == "open" and h.time > 1 then
            api.door(h.door, "close")
            h.time = 0
        end
    elseif h.phase == "waving" then
        if h.time > 2.85 then
            api.navigate(h.id, h.x, 0, h.outside, 1.35)
            h.phase = "turn"
        end
    elseif h.phase == "facing" then
        if near(a, h.fx, h.fz, 0.32) then
            h.phase, h.time = "arriving", 0
        end
    elseif h.phase == "arriving" then
        -- Finish the step toward the player before raising the arm.
        if h.time >= 0.28 then
            api.animate(h.id, "wave", false)
            h.phase, h.time = "waving", 0
        end
    elseif door.phase ~= "open" then
        if h.time > 0.8 and door.phase ~= "opening" then
            api.door(h.door, "open")
            h.time = 0
        end
    elseif h.phase == "opening" then
        api.navigate(h.id, h.x, 0, h.outside, 1.42)
        h.phase = "out"
    elseif h.phase == "out" and near(a, h.x, h.outside, 0.35) then
        -- Take the last step toward the actual player, then hold the gesture.
        local dx, dz = p.x - a.x, p.z - a.z
        local length = math.max(0.01, math.sqrt(dx*dx + dz*dz))
        h.fx, h.fz = a.x + 1.55*dx/length, a.z + 1.55*dz/length
        api.navigate(h.id, h.fx, 0, h.fz, 1.2)
        h.phase = "facing"
    elseif h.phase == "turn" and near(a, h.x, h.outside, 0.35) then
        api.navigate(h.id, h.x, 0, h.home, 1.42)
        h.phase = "home"
    elseif h.phase == "home" and near(a, h.x, h.home, 0.42) then
        api.door(h.door, "close")
        h.phase, h.time = "closing", 0
    end
end

local function service(api, p, dt)
    if chair == "small" and p.x > 28.4 and p.x < 32 and p.z < 5.7 then
        chair = "seen"
    elseif chair == "seen" and ((p.x > 34 and p.x < 37 and p.z < 5.95)
        or (p.x < 27.3 and api.door_status("editor_13").phase == "closed")
        or (p.x < 24 and p.z > 6.2)) then
        api.despawn("ordinary")
        api.spawn("editor_17", "oversized")
        chair = "changed"
    end

    -- Stage the silhouette while the partition still hides the pane.
    if guest == "waiting" and p.x > 28 and p.x < 37 and p.z < 5.95 then
        api.spawn("editor_15", "visitor")
        guest = "ready"
    elseif guest == "ready" and p.x < 27.3 and api.door_status("editor_13").phase == "closed"
        and api.exists("visitor") and not api.actor("visitor").player_visible then
        api.despawn("visitor")
        guest = "waiting"
    end
    if guest == "ready" and p.x > 33.6 and p.x < 37 and p.z > 2.1 and p.z < 5.5 then
        api.sound("editor_18", true)
        guest = "cry"
    elseif guest == "cry" or guest == "running" then
        scream += dt
        if scream >= 1.55 and scream - dt < 1.55 then api.sound("editor_18", false) end
        if guest == "cry" and scream > 0.72 and api.exists("visitor") then
            api.navigate("visitor", 40.85, 0, 1.1, 4.6)
            guest = "running"
        elseif guest == "running" and scream > 1.6 then
            local a = api.actor("visitor")
            if a.x > 40.35 and a.z < 1.65 then
                api.navigate("visitor", 40.85, 0, 4.65, 4.6)
                guest = "behind"
            end
        end
    elseif guest == "behind" then
        local a = api.actor("visitor")
        if a.x > 40.35 and a.z > 3.9 and not a.player_visible then
            api.despawn("visitor")
            guest = "gone"
        end
    end
end

return {
    start = function(api)
        api.spawn("editor_16", "ordinary")
        api.light("editor_light_23", false)
        api.light("editor_light_26", false)
        api.prompt("editor_prop_4", "Ring bell")
        api.prompt("editor_prop_5", "Light across the street")
        api.prompt(streetSwitch, "Street lights")
        api.door(shortcut, "lock")
    end,
    across = function(api)
        api.light("editor_light_23", true)
        api.enable("editor_prop_5", false)
    end,
    ring = function(api, event)
        if event.subject == streetSwitch then
            if street ~= "bright" then return end
            street = "dark"
            api.enable(streetSwitch, false)
        elseif event.subject == "editor_prop_4" and not rang then
            rang = true
            api.enable("editor_prop_4", false)
            api.sound("editor_11", true)
        end
    end,
    update = function(api, event)
        local p, dt = api.player(), event.dt
        service(api, p, dt)
        if street == "dark" and near(p, 35, 34, 2.35) then
            street = "greeting"
        end
        if street == "greeting" then
            local finished = true
            for _, h in ipairs(homes) do
                visit(api, p, h, dt)
                if h.phase ~= "done" then finished = false end
            end
            if finished then street = "quiet" end
        end
        if not settled then
            -- Leave time to turn through the door and see the chair settle.
            local inside = p.x > 28.2 and p.x < 42 and p.z > 6.2 and p.z < 9.85
            settling = inside and settling + dt or 0
            if settling >= 0.67 then
                settled = true
                api.physics("editor_physics_1", true)
            end
        end
        if not lit and p.x < 6 and p.z > 11 and p.z < 18 then
            if visited == "away" then
                api.light("editor_light_26", true)
                lit = true
            else
                visited = true
            end
        elseif visited == true and (p.x > 9 or p.z < 8) then
            visited = "away"
        end
        if not returned and p.x > 3 and p.x < 7 and p.z > 18.2 and p.z < 21 then
            api.door(shortcut, "unlock")
            api.door(shortcut, "open")
            returned = true
        end
        if rang and not answered then
            bellTime += dt
            -- A long wait on the porch must not spend the pause inside.
            local inside = p.x > 20.2 and p.x < 40 and p.z > 18.2 and p.z < 26.4
            insideTime = inside and insideTime + dt or 0
            if bellTime > 2 and insideTime >= 0.72 then
                answered = true
                api.sound("editor_11", true)
            end
        end
        if step == 0 and p.x > 10 and p.x < 12 and p.z > 6.3 and p.z < 8.7 then
            api.sound("editor_8", true)
            step = 1
        elseif step == 1 or step == 2 then
            echo += dt
            if step == 1 and echo >= 0.55 then
                api.sound("editor_9", true)
                step = 2
            elseif step == 2 and echo >= 1.34 then
                api.sound("editor_10", true)
                step = 3
            end
        end
    end,
}
