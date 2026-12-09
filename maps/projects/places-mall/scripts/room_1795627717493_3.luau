local next_greeting = 1
local greetings = {
    "Welcome! The little toys are over here.",
    "We're still putting out the Christmas stock.",
    "The snowglobes make good gifts. Just hold them tight.",
}
return {
    handle_event = function(api, event)
        api.message("Christmas Shop Elf", { greetings[next_greeting] })
        next_greeting = next_greeting % #greetings + 1
    end,
}