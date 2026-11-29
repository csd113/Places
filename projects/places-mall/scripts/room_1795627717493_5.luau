-- Paired mall shoppers. A native conversation suspends their route clock.
local adult = "editor_prop_384"
local child = "editor_prop_385"
local adultSeat = {id="editor_prop_33", x=4.09, z=19.8, contactX=4.37, contactY=0.46}
local childSeat = {id="editor_prop_386", x=4.19, z=18.63, contactX=4.438, contactY=0.327}
local clock, nextSample = 0, 0
local phase = "initial"
local loopCount, leg = 0, 0
local waitUntil, retryAfter, lastLeg = 0, 0, 0
local childAboard, childDispatched = false, false
local lastElf = ""
local story = {
    "We're doing some early Christmas shopping.",
    "We thought we'd get our Christmas shopping done early this year.",
    "We're getting a head start on Christmas shopping.",
}
local talking, variant = 0, 1
local route = {
    {{4.15,3.5,38.0},{4.15,3.5,37.28}},
    {{-2.6,3.5,37.55},{-1.65,3.5,37.65}},
    {{-2.62,3.5,24.42},{-2.37,3.5,25.05}},
    {{-5.3,3.5,24.44},{-4.55,3.5,24.12},"Christmas shop"},
    {{-2.6,3.5,23.65},{-2.1,3.5,24.34}},
    {{-1.55,3.5,19.85},{-2.25,3.5,20.45}},
    {{11.85,3.5,19.85},{11.1,3.5,20.28}},
    {{12.6,3.5,23.4},{12.05,3.5,24.15}},
    {{15.4,3.5,23.35},{14.6,3.5,24.12},"Appliance shop"},
    {{12.65,3.5,23.45},{12.14,3.5,24.15}},
    {{12.7,3.5,15.85},{12.15,3.5,16.45}},
    {{15.25,3.5,15.65},{14.52,3.5,16.36},"Bottle shop"},
    {{12.6,3.5,15.7},{12.1,3.5,16.5}},
    {{11.55,3.5,38.27},{12.2,3.5,37.67}},
    {{5.7368,3.5,37.2},{5.7368,3.5,38.2}},
}
local function note(api, detail)
    api.notice(string.format("Family %.2fs %s", clock, detail))
end
local function callSeat(api, actor, seat, motion)
    local standing = motion == "stand_up"
    api.ai_task(actor, "family_seat", {
        key="family_seat", priority=90,
        definition={task="use", point={
            target=seat.id, kind="chair", approach={seat.x,0,seat.z},
            contact={seat.contactX,seat.contactY,seat.z}, yaw_degrees=270, reach=1.15,
            contact_seconds=if motion=="seated_idle" then 0.05 else 2.4,
            hold_seconds=if standing then 0 else 600, clip=motion,
            socket=if standing then nil else "pelvis",
        }},
    })
end
local function seatPair(api, motion)
    callSeat(api, adult, adultSeat, motion)
    callSeat(api, child, childSeat, motion)
    retryAfter=clock+4
    phase="finding_seats"
end
local function close(a, x, y, z, radius)
    return (a.x-x)^2 + (a.y-y)^2 + (a.z-z)^2 <= radius^2
end
local function at(a, p)
    return close(a,p[1],p[2],p[3],0.49)
end
local function move(api, id, x,y,z, speed)
    api.navigate(id,x,y,z,speed)
end
local function nextLeg(api)
    local pair=route[leg]
    move(api,adult,pair[1][1],pair[1][2],pair[1][3],1.15)
    move(api,child,pair[2][1],pair[2][2],pair[2][3],1.10)
    lastLeg=clock
end
local function belt(api, id)
    api.ai_task(id, "belt_ride", {key="belt_ride", priority=100, definition={task="wait",seconds=30}})
end
return {
    handle_event=function(api,event)
        if event.kind~="interact" or (event.subject~=adult and event.subject~=child) or talking~=0 then return end
        local safe = phase=="resting" or phase=="clear_seats" or phase=="lower_route" or phase=="queue_up" or (phase=="shops" and leg>1)
        if phase=="return_path" then
            local a,c=api.actor(adult),api.actor(child)
            safe=a~=nil and c~=nil and a.z<28.2 and c.z<28.2
        end
        if not safe then
            api.notice("Talk to the family clear of the escalator.")
            return
        end
        if api.conversation(adult,child,"Shopper",story[variant]) then
            talking=1
        end
    end,
    update=function(api,event)
        if talking~=0 then
            if api.conversation_active(adult) then
                if talking==1 then
                    note(api,"dialogue variant "..variant.." began in "..phase)
                    variant=variant%#story+1
                end
                talking=2
                return
            end
            if talking==2 then note(api,"dialogue ended in "..phase) end
            talking=0
        end
        clock+=event.dt
        if phase=="initial" then seatPair(api,"seated_idle") end
        if clock<nextSample then return end
        nextSample=clock+0.16
        local a,c=api.actor(adult),api.actor(child)
        if not a or not c then return end
        if lastElf~="editor_task_1:complete" then
            local elf=api.actor("editor_prop_371")
            if elf and elf.ai_result and elf.ai_result~=lastElf then
                lastElf=elf.ai_result
                api.notice("Stocking elf result "..lastElf)
            end
        end
        if phase=="finding_seats" then
            if a.ai_phase=="seated" and c.ai_phase=="seated" then
                local seconds=if loopCount==0 then 60 else 600
                waitUntil=clock+seconds
                phase="resting"
                note(api,"both seats acknowledged, next departure in "..seconds.."s")
            elseif clock>=retryAfter then
                if not a.ai_task then
                    note(api,"adult seat retry "..tostring(a.ai_result))
                    callSeat(api,adult,adultSeat,"sit_down")
                end
                if not c.ai_task then
                    note(api,"child seat retry "..tostring(c.ai_result))
                    callSeat(api,child,childSeat,"sit_down")
                end
                retryAfter=clock+4
            end
        elseif phase=="resting" and clock>=waitUntil then
            callSeat(api,adult,adultSeat,"stand_up")
            callSeat(api,child,childSeat,"stand_up")
            waitUntil=clock+2.55
            phase="rising"
            note(api,"leaving both seats")
        elseif phase=="rising" and clock>=waitUntil then
            api.ai_task(adult,"family_seat",nil)
            api.ai_task(child,"family_seat",nil)
            move(api,adult,3.25,0,19.8,0.9)
            move(api,child,3.28,0,18.63,0.9)
            retryAfter=clock+12
            phase="clear_seats"
        elseif phase=="clear_seats" then
            if close(a,3.25,0,19.8,0.37) and close(c,3.28,0,18.63,0.37) then
                note(api,"both cleared the seats")
                move(api,adult,2.85,0,22,1.15)
                move(api,child,3.18,0,21.35,1.0)
                phase="lower_route"
            elseif clock>=retryAfter then
                note(api,string.format("seat egress stalled A=%.2f/%.2f C=%.2f/%.2f",a.x,a.z,c.x,c.z))
                move(api,adult,3.25,0,19.8,0.9)
                move(api,child,3.28,0,18.63,0.9)
                retryAfter=clock+12
            end
        elseif phase=="lower_route" and close(a,2.85,0,22,0.48) and close(c,3.18,0,21.35,0.48) then
            move(api,adult,4.1853,0,27.7,1.12)
            move(api,child,4.1853,0,26.7,1.0)
            phase="queue_up"
        elseif phase=="queue_up" and close(a,4.1853,0,27.7,0.48) and close(c,4.1853,0,26.7,0.48) then
            move(api,adult,4.1853,0,28.72,0.8)
            phase="board_up"
        elseif phase=="board_up" and a.z>=28.5 then
            move(api,child,4.1853,0,28.72,0.8)
            phase="ride_up"
        elseif phase=="ride_up" and a.y>3.43 and c.y>3.43 then
            note(api,"both rode to the upper concourse")
            leg=1
            nextLeg(api)
            phase="shops"
        elseif phase=="shops" then
            local pair=route[leg]
            if at(a,pair[1]) and at(c,pair[2]) then
                if pair[3] then note(api,"both visited "..pair[3]) end
                leg+=1
                if route[leg] then
                    nextLeg(api)
                else
                    move(api,adult,5.7368,3.30,35.60,0.8)
                    retryAfter=clock+15
                    phase="board_down"
                end
            elseif clock>=lastLeg+25 then
                note(api,"retrying blocked upper approach "..leg)
                nextLeg(api)
            end
        elseif phase=="board_down" then
            if a.y<3.46 and a.z<36.0 then
                belt(api,adult)
                childAboard,childDispatched=false,false
                retryAfter=clock+18
                phase="ride_down"
                note(api,"adult reached descending support")
            elseif clock>=retryAfter then
                note(api,string.format("adult crest retry %.3f/%.3f/%.3f",a.x,a.y,a.z))
                move(api,adult,5.7368,3.30,35.60,0.8)
                retryAfter=clock+15
            end
        elseif phase=="ride_down" then
            if not childDispatched and a.z<35.25 then
                move(api,child,5.7368,3.30,35.60,0.8)
                childDispatched=true
            end
            if childDispatched and not childAboard and c.y<3.46 and c.z<36.0 then
                belt(api,child)
                childAboard=true
                note(api,"child reached descending support")
            end
            if clock>=retryAfter and (a.y>=0.07 or c.y>=0.07) then
                note(api,string.format("descent check A %.2f/%.2f/%.2f C %.2f/%.2f/%.2f",a.x,a.y,a.z,c.x,c.y,c.z))
                retryAfter=clock+18
            end
            if a.y<0.07 and c.y<0.07 then
                api.ai_task(adult,"belt_ride",nil)
                api.ai_task(child,"belt_ride",nil)
                move(api,adult,3.15,0,19.8,1.1)
                move(api,child,2.95,0,18.63,1.08)
                phase="return_path"
                note(api,"both rode back to the lower concourse")
            end
        elseif phase=="return_path" and close(a,3.15,0,19.8,0.49) and close(c,2.95,0,18.63,0.49) then
            loopCount+=1
            seatPair(api,"sit_down")
        end
    end,
}
