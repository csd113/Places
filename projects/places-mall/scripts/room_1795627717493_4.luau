local next_line = 1
local lines = {
    "The tall refrigerator is over by the back wall.",
    "You can compare the two ranges side by side.",
    "The cream enamel cooker has a window in the oven door.",
    "The kettle and toaster are on the display table.",
}
return {
    handle_event = function(api, event)
        api.message("Kitchen Appliance Clerk", { lines[next_line] })
        next_line = next_line % #lines + 1
    end,
}
