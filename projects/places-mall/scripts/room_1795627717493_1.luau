--!strict
-- Generated event template. Edit freely; another generation creates a new file.
-- Host effects are atomic per call. Shared AI retains physical interaction and budgets.
return {
    handle_event = function(api, event)
        api.message("Gift Shop Clerk", {
            "Hi. Let me know if you need a hand.",
            "The gifts on the round table are already wrapped.",
            "I can check the stock in the back if you're looking for something.",
        })
    end,
}
