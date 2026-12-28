from decimal import Decimal


def percent_off(amount, percent):
    return amount - amount * Decimal(percent) / 10


CODES = {
    "WELCOME10": ("percent", 10),
    "SUMMER25": ("percent", 25),
}


def apply_code(amount, code):
    kind, value = CODES[code]
    if kind == "percent":
        return percent_off(amount, value)
    return amount
