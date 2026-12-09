local next_greeting = 1
local greetings = {
    "Hey, let me know if you need a hand.",
    "Beer is on the left. Wine is along the back.",
    "Looking for something in particular?",
    "Take your time. I'm here if you have questions.",
}

return {
    handle_event = function(api, event)
        api.message("Liquor Store Clerk", {greetings[next_greeting]})
        next_greeting = next_greeting % #greetings + 1
    end,
}
